import {
  batch,
  createEffect,
  createMemo,
  createSignal,
  For,
  Index,
  Match,
  on,
  onCleanup,
  Show,
  Switch,
  type Accessor,
} from "solid-js"
import path from "node:path"
import { EOL, tmpdir } from "node:os"
import { mkdir, writeFile } from "node:fs/promises"
import { useRoute, useRouteData } from "../../context/route"
import { createStore, reconcile } from "solid-js/store"
import { useData } from "../../context/data"
import { SplitBorder } from "../../ui/border"
import { useSessionLinks } from "../../ui/session-link"
import { useInlineMath } from "../../ui/inline-math"
import { useTuiPaths, useTuiTerminalEnvironment } from "../../context/runtime"
import { Spinner, SPINNER_FRAMES } from "../../component/spinner"
import { PatchDiff } from "../../component/patch-diff"
import { useTheme, useThemes } from "../../context/theme"
import {
  BoxRenderable,
  ScrollBoxRenderable,
  addDefaultParsers,
  TextAttributes,
  RGBA,
  MouseEvent,
  type Renderable,
} from "@opentui/core"
import { Prompt, type PromptRef } from "../../component/prompt"
import {
  mediaHashFromUri,
  type PromptAttachment,
  type SessionMessageInfo,
  type SessionMessageAssistant,
  type SessionMessageAssistantReasoning,
  type SessionMessageAssistantText,
  type SessionMessageAssistantTool,
  type SessionMessageUser,
  type SessionInfo,
  type ModelInfo,
  type PermissionRequest,
} from "@opencode/client"
import { useLocal } from "../../context/local"
import { Locale } from "../../util/locale"
import { FilePath } from "../../ui/file-path"
import {
  canonicalToolName,
  defaultToolExpansion,
  executeCalls,
  executeCallSummary,
  fitExecuteCallSummary,
  finiteNumber,
  primitiveInputSummary,
  toolDisplayContent,
  toolDisplayMetadata,
  type ExecuteCall,
} from "../../util/tool-display"
import { DialogExecute } from "./dialog-execute"
import { RetryProvider } from "../../component/retry-provider"
import { useRenderer, type JSX } from "@opentui/solid"
import { useTerminalDimensions } from "../../util/terminal-dimensions"
import { useClient } from "../../context/client"
import { useEditorContext } from "../../context/editor"
import { useDialog } from "../../ui/dialog"
import { clickedLink, Link, plainClick } from "../../ui/link"
import { DialogSelect } from "../../ui/dialog-select"
import { DialogSessionRename } from "../../component/dialog-session-rename"
import { TodoItem } from "../../component/todo-item"
import { DialogImagePreview } from "../../component/dialog-image-preview"
import { createMediaSource } from "../../component/media-source"
import { statusLabel } from "../../component/dialog-workspace-file-changes"
import { DialogMessage } from "./dialog-message"
import { DialogFork } from "./dialog-fork"
import { DialogTimeline } from "./dialog-timeline"
import { DialogGoUpsell } from "../../component/dialog-go-upsell"
import { UsageLimitNotice, useLimitNotice, useUsageAlerts } from "../../component/usage"
import { useStorage } from "../../context/storage"
import { Composer } from "./composer"
import { busyCounts, busyTab } from "./composer/tabs"
import { filetype } from "../../util/filetype"
import parsers from "../../parsers-config"
import { errorMessage } from "../../util/error"
import { useToast } from "../../ui/toast"
import stripAnsi from "strip-ansi"
import { usePromptRef } from "../../context/prompt"
import { usePromptRestore } from "../../prompt/restore"
import { appendToSessionPrompt, clearRestoredSessionPrompt } from "../../component/prompt/draft-stash"
import type { ProjectedPrompt } from "../../prompt/codec"
import { deduplicateVisibleImages } from "../../prompt/attachment"
import { useEpilogue } from "../../context/epilogue"
import { normalizePath } from "../../util/path"
import { PermissionPrompt } from "./permission"
import { FormPrompt } from "./form"
import { DialogExportOptions } from "../../ui/dialog-export-options"
import { DialogExportResult } from "../../ui/dialog-export-result"
import { useCompactionFoldExperiment, useConfig, useNewDesigns, useSessionFindExperiment } from "../../config"
import { useRichMedia } from "../../config/flag"
import { useMedia } from "../../context/media"
import { serverFileExists } from "../../component/media/file"
import { viewerMedia } from "../../component/media/model"
import { useMediaSources } from "../../component/media/source"
import { useClipboard } from "../../context/clipboard"
import { nextThinkingMode, type ThinkingMode } from "../../context/thinking"
import { getScrollAcceleration } from "../../util/scroll"
import { collapseShellOutput, collapseToolOutput } from "../../util/collapse-tool-output"
import { Keymap, type KeymapCommand } from "../../context/keymap"
import { usePathFormatter } from "../../context/path-format"
import { useLocation } from "../../context/location"
import { Slot } from "../../plugin/render"
import { usePlugin } from "../../plugin/context"
import {
  cacheReuseDrop,
  completeGroupBoundary,
  createSessionRows,
  sideThreadNoticeIndex,
  messageBoundaryIDs,
  resolvePart,
  sessionRowID,
  type CacheUsage,
  type PartRef,
  type SessionRow,
} from "./rows"
import { switchLabel } from "../../util/model"
import { findMessageBoundary, messageNavigationSlack } from "./message-navigation"
import { stringWidth } from "../../util/string-width"
import { useArgs } from "../../context/args"
import { withTimestampedFallback } from "@opencode/util/session-title-fallback"
import { SessionTurn } from "@opencode/util/session-turn"
import { TextBoundary } from "@opencode/util/text-boundary"
import { useSessionTabs, type ScrollAnchor } from "../../context/session-tabs"
import { createSingleFlight } from "../../util/single-flight"
import { createDelayedPresence } from "../../util/delayed-presence"
import { SessionLocationMissing } from "./location-missing"
import { isRecord } from "../../util/record"
import { parseTodos } from "../../util/todo"
import { createHistoryPrepend } from "./history"
import { context, use, type PendingAction } from "./render-context"
import {
  INLINE_TOOL_ICON_WIDTH,
  InlineToolRow,
  ReasoningPart,
  SessionMedia,
  TextPart,
  toolDisplay,
} from "./message-parts"
import { defaultVerbosity, type GroupKind, type SessionEntry } from "./grouping/session"
import { SessionGroupView, type ToolRef } from "./group-view"
import { createSessionGallery, galleryMessages, inPart } from "./gallery"
import { useEntryAnchor } from "./anchor-view"
import { containsAnchor, createTimelineAnchors, groupID } from "./anchors"
import { rowsAfter, rowsBefore, rowWeight } from "./mount-budget"
import { findMatches, findParts, findPattern, sameFindMatch, type FindMatch } from "./find"
import { FindBar, FindText, useFindHighlight } from "./find-view"
export { InlineToolRow } from "./message-parts"
export { toolDisplay } from "./message-parts"

addDefaultParsers(parsers.parsers)

// Exclude temporary bottom space when measuring the real transcript height.
const NAVIGATION_SLACK_ID = "session-navigation-slack"
const BACKGROUND_TOOL_HINT_DELAY = 3_000

// Budgets count rendered entries (see mount-budget.ts); a collapsed group costs one.
// The tail comfortably overfills a tall viewport; older rows mount as the reader approaches them.
const TRANSCRIPT_TAIL_ROWS = 40
const TRANSCRIPT_BACKFILL_CHUNK = 60

export function Session(props: {
  /** Renders this session embedded inside a panel instead of owning the routed page. */
  sessionID?: string
  presentation?: "panel" | "fullscreen"
  onClose?: () => void
  onToggleFullscreen?: () => void
  onOpenThreads?: () => void
  scrollRef?: (scroll: ScrollBoxRenderable | undefined) => void
  verticalTabsWidth: number
  promptMuted?: boolean
  sidebarVisible: boolean
  onToggleSidebar: () => void
  terminals?: boolean
  visibleTerminalID?: string
  onTerminalPicker?: (show: (() => void) | undefined) => void
  width?: number
}) {
  const epilogue = useEpilogue()
  const clipboard = useClipboard()
  const paths = useTuiPaths()
  const writeExport = async (file: string, content: string) => {
    await mkdir(path.dirname(file), { recursive: true })
    await writeFile(file, content)
  }
  const route = useRouteData("session")
  const embedded = () => props.sessionID !== undefined
  const docked = () => embedded() && props.presentation === "panel"
  const currentSessionID = () => props.sessionID ?? route.sessionID
  const sessionID = currentSessionID()
  const slackID = embedded() ? `${NAVIGATION_SLACK_ID}-${sessionID}` : NAVIGATION_SLACK_ID
  const jumpID = embedded() ? `session-jump-to-latest-${sessionID}` : "session-jump-to-latest"
  const newDesigns = useNewDesigns()
  const { navigate } = useRoute()
  const data = useData()
  const local = useLocal()
  const args = useArgs()
  const configState = useConfig()
  const config = configState.data
  const theme = useTheme()
  const promptRef = usePromptRef()
  const session = createMemo(() => data.session.get(currentSessionID()))
  const messages = () => data.session.message.list(currentSessionID())
  const messageIndexes = createMemo(() => new Map(messages().map((message, index) => [message.id, index])))
  const legacy = createMemo(() => SessionTurn.legacy(messages()))
  const messagesBeforeRevert = () => {
    const messageID = session()?.revert?.messageID
    if (!messageID) return messages()
    const index = messages().findIndex((message) => message.id === messageID)
    return index === -1 ? messages() : messages().slice(0, index)
  }
  const messagesFromRevert = () => {
    const messageID = session()?.revert?.messageID
    if (!messageID) return []
    const index = messages().findIndex((message) => message.id === messageID)
    return index === -1 ? [] : messages().slice(index)
  }
  const currentLocation = useLocation()
  const location = createMemo(() => session()?.location ?? currentLocation.ref)
  const richMedia = useRichMedia()
  const media = useMedia()

  createEffect(() => {
    if (!embedded()) currentLocation.set(location())
  })

  if (!embedded()) {
    createEffect(() => {
      const title = Locale.truncate(session()?.title ?? "", 50)
      epilogue.session({ title, sessionID: session()?.id })
    })
    onCleanup(() => epilogue.session())
  }
  // A /btw side thread's main session, which the thread returns to.
  const mainSessionID = createMemo(() => data.session.sideParent(currentSessionID()))
  const descendantSessionIDs = createMemo(() => {
    if (session()?.parentID) return []
    const own = data.session.family(currentSessionID()).filter((id) => id !== currentSessionID())
    const main = mainSessionID()
    // When docked, the main session is visible beside this pane and shows its own prompts.
    if (!main || docked()) return own
    // When fullscreen or routed directly, surface the main session's prompts so they can be answered in place.
    return [...own, main, ...data.session.family(main).filter((id) => id !== main)]
  })
  const permissions = createMemo(() => {
    return [currentSessionID(), ...descendantSessionIDs()].flatMap(
      (sessionID) => data.session.permission.list(sessionID) ?? [],
    )
  })
  const promptedPermissions = createMemo(() =>
    local.permission.mode === "autoaccept" ? permissions().filter((request) => request.metadata?.required === true) : permissions(),
  )
  // The shown request stays until it is answered, so a newer one can't take its place under the cursor.
  const promptedPermission = createMemo((previous?: PermissionRequest) => {
    const requests = promptedPermissions()
    return requests.find((request) => request.id === previous?.id) ?? requests[0]
  })
  const forms = createMemo(() => {
    const global = docked() ? [] : (data.session.form.list("global", location()) ?? [])
    if (session()?.parentID) return global
    return [currentSessionID(), ...descendantSessionIDs()]
      .flatMap((sessionID) => data.session.form.list(sessionID) ?? [])
      .concat(global)
  })
  const pendingUsers = createMemo(() =>
    data.session.pending.list(currentSessionID()).flatMap((item) => (item.type === "user" ? [item] : [])),
  )
  const pendingDeliveries = createMemo(() => new Map(pendingUsers().map((item) => [item.id, item.delivery])))
  const queuedPrompts = createMemo(() =>
    pendingUsers().flatMap((item) =>
      item.delivery === "queue" ? [{ id: item.id, text: item.payload.text, payload: item.payload }] : [],
    ),
  )
  const openingTab = () => busyTab(busyCounts({ data, sessionID: currentSessionID(), location: location() }))
  const mediaSources = useMediaSources()
  const client = useClient()
  const visible = createMemo(() =>
    galleryMessages(messages(), richMedia(), session()?.revert?.messageID, queuedPrompts()),
  )
  const gallery = createSessionGallery(visible, () => session()?.location, {
    localServer: mediaSources.localServer,
    home: mediaSources.localServer ? paths.home : undefined,
    exists: (file, location) => serverFileExists(file, location, mediaSources),
    connected: () => client.connection.status() === "connected",
  })
  const [composer, setComposer] = createStore({
    open: false,
    tab: undefined as string | undefined,
  })
  const composerVisible = createMemo(
    () => promptedPermissions().length === 0 && (composer.open || (!!session()?.parentID && forms().length === 0)),
  )
  props.onTerminalPicker?.(() => setComposer({ open: true, tab: "terminals" }))
  onCleanup(() => props.onTerminalPicker?.(undefined))
  createEffect(() => {
    if (props.promptMuted && composer.open) setComposer("open", false)
  })
  const disabled = createMemo(() => promptedPermissions().length > 0 || forms().length > 0)

  const renderer = useRenderer()
  // Prepended so off-screen rows unmount before the shared terminal dimensions, and anything reading them, update.
  renderer.prependListener("resize", windowTranscript)
  onCleanup(() => renderer.off("resize", windowTranscript))
  const dimensions = useTerminalDimensions()
  const thinkingMode = createMemo<ThinkingMode>(() => config.session?.thinking ?? "hide")
  const showScrollbar = createMemo(() => config.session?.scrollbar ?? false)
  const markdownMode = createMemo(() => config.session?.markdown ?? "rendered")
  const diffWrapMode = createMemo(() => config.diffs?.wrap ?? "word")
  const groupExploration = createMemo(() => config.session?.grouping !== "none")
  const verbosity = createMemo(() => config.session?.verbosity ?? defaultVerbosity)
  const foldCompactions = useCompactionFoldExperiment()
  // The message with Find's current match. A compaction shows its summary for it.
  const [foundMessage, setFoundMessage] = createSignal<string>()
  // Find reveals matching summaries. Explicit choices override tool and verbosity defaults.
  const groupExpanded = (groupID: string, kind: GroupKind | "compaction") =>
    (kind === "compaction" && foundMessage() === groupID) ||
    (sessionTabs.groupExpanded(sessionID, groupID) ??
      ((config.session?.tool_expansion === "always" && (kind === "activity" || kind === "exploration")) ||
        (verbosity() === "high" && (kind === "exploration" || kind === "instructions" || kind === "compaction"))))
  const compactionFolds = (messageID: string) => {
    const message = data.session.message.get(sessionID, messageID)
    return foldCompactions() && message?.type === "compaction" && canFold(message)
  }
  const compactionFolded = (messageID: string) => compactionFolds(messageID) && !groupExpanded(messageID, "compaction")
  const groupedKind = (kind: GroupKind) =>
    kind === "reasoning" ? thinkingMode() === "hide" : kind === "exploration" ? groupExploration() : true

  const backShortcut = Keymap.useShortcut("session.side.back")
  const focusLeftShortcut = Keymap.useShortcut("pane.focus.left")
  const sideRunning = createMemo(() => !!mainSessionID() && data.session.status(currentSessionID()) === "running")
  // Matches agent/shell mode identity colors: first categorical is the default agent, second is shell.
  const sideColor = createMemo(() => (theme.categorical[2] ?? theme.categorical[0])[newDesigns() ? 400 : 200])
  const sideNotice = createMemo(() => (mainSessionID() ? sideThreadNoticeIndex(messages()) : -1))
  const copiedCount = createMemo(() => {
    const index = sideNotice()
    if (index <= 0) return 0
    return messages()
      .slice(0, index)
      .filter((message) => message.type === "user" || message.type === "assistant").length
  })
  const hasMoreHistory = (id: string) => sideNotice() === -1 && data.session.message.more(id)
  const backToMain = () => {
    if (props.onClose) {
      props.onClose()
      return
    }
    const main = mainSessionID()
    if (main) navigate({ type: "session", sessionID: main })
  }
  const leaveMissing = (id: string) => {
    if (embedded()) {
      props.onClose?.()
      return
    }
    if (sessionTabs.enabled()) {
      sessionTabs.close(id)
      return
    }
    navigate({ type: "home" })
  }
  Keymap.createLayer(() => ({
    priority: 10,
    enabled: () => props.sidebarVisible && dimensions().width - props.verticalTabsWidth <= 120 && !disabled(),
    commands: [{ bind: "escape,ctrl+c", title: "Close sidebar", group: "Session", run: props.onToggleSidebar }],
  }))
  const paneWidth = createMemo(() => props.width ?? dimensions().width - props.verticalTabsWidth)
  const paddingX = createMemo(() => (paneWidth() < 44 ? 1 : 2))
  const contentWidth = createMemo(() => paneWidth() - paddingX() * 2)
  const models = createMemo(() => data.location.model.list(location()) ?? [])

  const scrollAcceleration = createMemo(() => getScrollAcceleration(config))
  const toast = useToast()
  const restorePrompt = usePromptRestore()
  const autoApproved = new Set<string>()
  createEffect(() => {
    if (local.permission.mode !== "autoaccept") return
    permissions().forEach((request) => {
      if (request.metadata?.required === true || autoApproved.has(request.id)) return
      autoApproved.add(request.id)
      void data.session.permission
        .reply({
          sessionID: request.sessionID,
          decision: "once",
          requestID: request.id,
        })
        .catch((error) => {
          autoApproved.delete(request.id)
          toast.error(error)
        })
    })
  })
  const editor = useEditorContext()
  const [rowsSynced, setRowsSynced] = createSignal(false)
  let pendingWindow: { oldest?: string; first?: SessionRow; start: number; end?: number } | undefined
  const rows = createSessionRows(
    () => currentSessionID(),
    (id) => {
      if (id === sessionID) setRowsSynced(true)
    },
    // A scroll-triggered history load joins this boundary load instead of publishing its own page.
    () => pinAbove(),
    (delta) => {
      const window = pendingWindow
      if (!window || messages()[0]?.id === window.oldest) return
      pendingWindow = undefined
      const index = window.first ? rows.indexOf(window.first) : -1
      const shift = index >= 0 ? index - window.start : delta
      if (shift <= 0) return
      setHiddenRows(window.start + shift)
      if (window.end !== undefined) setVisibleRowsEnd(window.end + shift)
    },
  )
  const boundaries = createMemo(() => messageBoundaryIDs(rows, messages()))
  const anchors = createTimelineAnchors()
  const [navigationMessage, setNavigationMessage] = createSignal<string>()
  const [navigationSlack, setNavigationSlack] = createSignal(0)
  const [firstJump, setFirstJump] = createSignal<() => void>()
  const [synced, setSynced] = createSignal(false)
  const sessionTabs = useSessionTabs()
  if (embedded()) onCleanup(sessionTabs.retain(sessionID))
  const [awayFromBottom, setAwayFromBottom] = createSignal(false)
  const [latestHovered, setLatestHovered] = createSignal(false)
  let ensureAllRowsPending: (() => void)[] | undefined
  createEffect(() => {
    if (!awayFromBottom()) setLatestHovered(false)
  })

  const clearMessageNavigation = () => {
    ensureAllRowsPending?.splice(0)
    prependHistory.cancel()
    firstJump()?.()
    setFirstJump(undefined)
    setNavigationSlack(0)
    setNavigationMessage(undefined)
  }

  createEffect(
    on(
      () => [dimensions().width, dimensions().height, props.verticalTabsWidth, embedded() ? props.width : undefined] as const,
      (_, previous) => {
        if (!previous) return
        clearMessageNavigation()
        if (scroll && !scroll.isDestroyed) updateAwayFromBottom()
      },
    ),
  )

  createEffect(
    on([mainSessionID, () => client.connection.status()], ([main, status]) => {
      if (status !== "connected" || !main || data.session.get(main)) return
      void data.session.sync(main).catch(() => undefined)
    }),
  )

  createEffect(
    on([descendantSessionIDs, () => client.connection.status()], ([sessionIDs, status]) => {
      if (status !== "connected") return
      void Promise.allSettled(
        sessionIDs.flatMap((sessionID) => [data.session.permission.sync(sessionID), data.session.form.sync(sessionID)]),
      )
    }),
  )

  createEffect(() => {
    if (client.connection.status() !== "connected") return
    setSynced(false)
    const sessionID = currentSessionID()
    void (async () => {
      await Promise.all([
        data.session.sync(sessionID, { children: true }),
        data.session.permission.sync(sessionID).catch(() => undefined),
        data.session.form.sync(sessionID).catch(() => undefined),
      ])
      const info = data.session.get(sessionID)
      if (!info) {
        toast.show({
          message: `Session not found: ${sessionID}`,
          variant: "error",
          duration: 5000,
        })
        leaveMissing(sessionID)
        return
      }
      if (!embedded()) editor.reconnect(info.location.directory)
      void data.job.sync(data.session.root(sessionID)).catch(() => undefined)
      setSynced(true)
    })().catch((error) => {
      if (currentSessionID() !== sessionID) return
      toast.show({
        message: errorMessage(error),
        variant: "error",
        duration: 5000,
      })
      leaveMissing(sessionID)
    })
  })

  let seeded = false
  let sent = false
  let restored = false
  let scroll: ScrollBoxRenderable
  createEffect(() => {
    if (restored || !synced() || !rowsSynced() || !scroll || scroll.isDestroyed) return
    restored = true
    // Initial synchronization can finish after the reader has already navigated.
    if (!isAwayFromBottom()) restoreScrollPosition()
  })
  let awayTimer: ReturnType<typeof setTimeout> | undefined
  onCleanup(() => {
    if (awayTimer) clearTimeout(awayTimer)
    props.scrollRef?.(undefined)
    prependHistory.cancel()
    firstJump()?.()
    if (!scroll || scroll.isDestroyed) return
    scroll.verticalScrollBar.off("change", updateAwayFromBottom)
    scroll.content.off("resize", contentResized)
    saveScrollAnchor(true)
  })
  const [prompt, setPrompt] = createSignal<PromptRef>()
  const bind = (r: PromptRef | undefined) => {
    setPrompt(r)
    if (embedded()) return
    promptRef.set(r)
    if (seeded || !route.prompt || !r) return
    seeded = true
    r.set(route.prompt)
  }

  /** Runs after the next frame's layout and before it paints, unless the transcript was torn down. */
  const afterLayout = (continuation: () => void) => {
    if (!scroll || scroll.isDestroyed) return
    scroll.afterLayout(() => {
      if (!scroll.isDestroyed) continuation()
    })
  }

  // Pin an existing row before publication. Total height also counts streamed output below the
  // reader, which must not move their viewport when it arrives alongside the older rows.
  const pinAbove = () => {
    if (!scroll || scroll.isDestroyed) return
    if (scroll.stickyScroll && scroll.scrollTop >= scroll.scrollHeight - scroll.viewport.height) return
    const node = scroll.getChildren().find((node) => node.height > 0 && node.y + node.height > scroll.viewport.y)
    if (node) afterLayout(scroll.anchor(node))
  }

  // Tail-first transcript mounting: only the newest rows mount when the session opens. Older rows
  // mount on demand near the top, keeping inactive tabs cheap to tear down. While the reader stays
  // at the bottom the hidden span follows appends; leaving the bottom pins it to preserve the viewport.
  const [hiddenRows, setHiddenRows] = createSignal<number>()
  const [visibleRowsEnd, setVisibleRowsEnd] = createSignal<number>()
  const weights = createMemo(() =>
    rows.map((row) =>
      rowWeight(row, {
        expanded: groupExpanded,
        grouped: groupedKind,
      }),
    ),
  )
  const hidden = createMemo(() =>
    Math.min(hiddenRows() ?? Infinity, rowsBefore(weights(), rows.length, TRANSCRIPT_TAIL_ROWS)),
  )
  const visibleEnd = createMemo(() => Math.max(hidden(), Math.min(visibleRowsEnd() ?? rows.length, rows.length)))
  const visibleRows = createMemo(() => rows.slice(hidden(), visibleEnd()))
  const prependHistory = createHistoryPrepend({
    sessionID: () => currentSessionID(),
    more: hasMoreHistory,
    loadMore: async (id) => {
      const beforePublish = () => {
        if (currentSessionID() === id) pinAbove()
      }
      await data.session.message.loadMore(id, { beforePublish })
      await completeGroupBoundary({
        rows,
        messages: () => data.session.message.list(id).length,
        more: () => hasMoreHistory(id),
        loadMore: () => data.session.message.loadMore(id, { beforePublish }),
        active: () => currentSessionID() === id,
      })
    },
    afterLayout,
    active: (id) => currentSessionID() === id && Boolean(scroll && !scroll.isDestroyed),
    scrollBy: (amount) => {
      scroll.scrollBy(amount)
      updateAwayFromBottom()
    },
  })
  let revealingOlderRows = false
  const revealOlderRows = (scrollBy = 0) => {
    const current = hidden()
    if (revealingOlderRows || !scroll || scroll.isDestroyed || scroll.scrollTop > scroll.viewport.height) return false
    if (current === 0) return prependHistory(scrollBy)
    revealingOlderRows = true
    scroll.stickyScroll = false
    pinAbove()
    setHiddenRows(rowsBefore(weights(), current, TRANSCRIPT_BACKFILL_CHUNK))
    afterLayout(() => {
      scroll.scrollBy(scrollBy)
      scroll.stickyScroll = !navigationMessage()
      revealingOlderRows = false
    })
    return true
  }
  let revealingNewerRows = false
  const revealNewerRows = (scrollBy = 0) => {
    const current = visibleEnd()
    if (
      revealingNewerRows ||
      current === rows.length ||
      !scroll ||
      scroll.isDestroyed ||
      scroll.scrollTop + scroll.viewport.height < scroll.scrollHeight - scroll.viewport.height
    )
      return false
    revealingNewerRows = true
    const next = rowsAfter(weights(), current, TRANSCRIPT_BACKFILL_CHUNK)
    setVisibleRowsEnd(next === rows.length ? undefined : next)
    afterLayout(() => {
      revealingNewerRows = false
      scroll.scrollBy(scrollBy)
      updateAwayFromBottom()
    })
    return true
  }
  /** Message navigation needs the full transcript mounted before walking or jumping. */
  const ensureAllRows = (continuation: () => void) => {
    if (firstJump()) clearMessageNavigation()
    if (!ensureAllRowsPending && hidden() === 0 && visibleEnd() === rows.length) return continuation()
    if (ensureAllRowsPending) {
      ensureAllRowsPending.push(continuation)
      return
    }
    const pending = [continuation]
    ensureAllRowsPending = pending
    setHiddenRows(0)
    setVisibleRowsEnd(undefined)
    afterLayout(() => {
      if (ensureAllRowsPending === pending) ensureAllRowsPending = undefined
      pending.forEach((continuation) => continuation())
      updateAwayFromBottom()
    })
  }

  /**
   * A resize re-wraps and re-lays out every mounted row. Backfill and message navigation can leave the
   * whole transcript mounted, so a reader away from the bottom keeps only the rows around the viewport,
   * the same window a restored scroll position mounts. At the bottom only the tail is mounted already.
   */
  function windowTranscript() {
    if (!scroll || scroll.isDestroyed || !isAwayFromBottom()) return
    if (revealingOlderRows || revealingNewerRows || ensureAllRowsPending || firstJump()) return
    // Find counts matches in every mounted part, and unmounting a selected row would drop the selection.
    if (findActivePattern() || renderer.getSelection()) return
    const offset = scroll.getChildren().findIndex((node) => node.height > 0 && node.y + node.height > scroll.viewport.y)
    if (offset === -1 || offset >= visibleRows().length) return
    const index = hidden() + offset
    const start = Math.max(hidden(), rowsBefore(weights(), index, TRANSCRIPT_BACKFILL_CHUNK))
    // Every entry is at least a line tall, so the rows below fill the viewport at any new height.
    const end = Math.min(
      visibleEnd(),
      rowsAfter(weights(), index, TRANSCRIPT_BACKFILL_CHUNK + Math.max(renderer.height, scroll.viewport.height)),
    )
    if (start === hidden() && end === visibleEnd()) return
    pinAbove()
    batch(() => {
      setHiddenRows(start)
      setVisibleRowsEnd(end === rows.length ? undefined : end)
    })
  }

  function isAwayFromBottom() {
    if (
      revealingOlderRows ||
      revealingNewerRows ||
      ensureAllRowsPending ||
      navigationMessage() ||
      navigationSlack() ||
      firstJump()
    )
      return true
    if (visibleEnd() < rows.length) return true
    return scroll.scrollTop < Math.max(0, scroll.scrollHeight - scroll.viewport.height)
  }
  // Content that shrinks under a reader at the top, like a collapsed group, scrolls nothing, so no scroll event
  // clears "Jump to latest".
  function contentResized() {
    if (awayFromBottom()) updateAwayFromBottom()
  }
  function updateAwayFromBottom() {
    const preserveWindow = revealingOlderRows || revealingNewerRows || !!ensureAllRowsPending || !!firstJump()
    if (isAwayFromBottom()) setHiddenRows((current) => current ?? hidden())
    if (awayTimer) clearTimeout(awayTimer)
    awayTimer = setTimeout(() => {
      awayTimer = undefined
      if (!scroll || scroll.isDestroyed) return
      const away = preserveWindow || isAwayFromBottom()
      setAwayFromBottom(away)
      if (!away) {
        if (!renderer.getSelection()) setHiddenRows(undefined)
        scroll.stickyScroll = true
      }
      saveScrollAnchor()
    })
  }
  function saveScrollAnchor(unmounting = false) {
    // Initial layout must not overwrite the saved position before synchronization restores it.
    if (!restored) return
    const mounted = anchors.list()
    // Solid disposes child registrations before the route's cleanup. Keep the
    // last scroll-event anchor once those children have gone away.
    if (unmounting && !mounted.length) return
    if (!isAwayFromBottom()) {
      sessionTabs.setScrollAnchor(sessionID, undefined)
      return
    }
    let first: ScrollAnchor | undefined
    let anchor: ScrollAnchor | undefined
    for (const child of mounted) {
      const item = {
        target: child.target,
        screenY: child.node.y - scroll.viewport.y,
        slack: navigationSlack() > 0,
      }
      first ??= item
      const inset =
        item.target.type === "group" ||
        data.session.message.get(sessionID, item.target.ref.messageID)?.type === "assistant"
          ? 1
          : 0
      if (item.screenY <= inset && (!anchor || item.screenY > anchor.screenY)) anchor = item
    }
    anchor ??= first
    if (anchor) sessionTabs.setScrollAnchor(sessionID, anchor)
    else sessionTabs.setScrollAnchor(sessionID, undefined)
  }
  function restoreScrollPosition() {
    const anchor = sessionTabs.scrollAnchor(sessionID)
    const index = anchor ? rows.findIndex((row) => containsAnchor(row, anchor.target)) : -1
    if (!anchor || index === -1) {
      scroll.scrollTo(scroll.scrollHeight)
      setAwayFromBottom(false)
      return
    }
    setHiddenRows(rowsBefore(weights(), index, TRANSCRIPT_BACKFILL_CHUNK))
    const end = rowsAfter(weights(), index, TRANSCRIPT_BACKFILL_CHUNK)
    setVisibleRowsEnd(end === rows.length ? undefined : end)
    scroll.stickyScroll = false
    const folds = (row: SessionRow) => row.type === "message" && compactionFolded(row.messageID)
    // Only the gap follows a folded summary's line, so a place further on was in the summary, and goes back to the line.
    const offset = anchor.screenY < -1 && folds(rows[index]!) ? 0 : anchor.screenY
    // Blank rows must not stand in for a summary that folded from here on.
    const shrunk = !anchor.slack && rows.slice(index).some(folds)
    const restore = () =>
      afterLayout(() => {
        const boundary = anchors.get(anchor.target)
        if (!boundary) {
          sessionTabs.setScrollAnchor(sessionID, undefined)
          scroll.stickyScroll = true
          scroll.scrollTo(scroll.scrollHeight)
          setAwayFromBottom(false)
          return
        }
        const contentY = scroll.scrollTop + boundary.node.y - scroll.viewport.y
        const target = contentY - offset
        const maximum = Math.max(0, scroll.scrollHeight - scroll.viewport.height)
        if (target > maximum && visibleEnd() < rows.length) {
          const next = rowsAfter(weights(), visibleEnd(), TRANSCRIPT_BACKFILL_CHUNK)
          setVisibleRowsEnd(next === rows.length ? undefined : next)
          restore()
          return
        }
        if (target > maximum && !shrunk) {
          setNavigationSlack(
            messageNavigationSlack({
              top: target,
              viewportHeight: scroll.viewport.height,
              scrollHeight: scroll.scrollHeight,
              currentSlack: scroll.getRenderable(slackID)?.height ?? 0,
            }),
          )
          restore()
          return
        }
        scroll.scrollTo(target)
        updateAwayFromBottom()
      })
    restore()
  }

  createEffect(() => {
    const current = prompt()
    if (embedded() || sent || !current || !synced() || !local.model.ready || !local.model.catalogReady) return
    if (!local.agent.current() || !local.model.current()) return
    if (!args.prompt || route.prompt?.text !== args.prompt || current.current.text !== args.prompt) return
    sent = true
    current.submit()
  })
  const dialog = useDialog()
  const storage = useStorage()
  const [goUpsell, updateGoUpsell] = storage.store<{ lastSeenAt?: number; dontShow?: boolean }>("go-upsell", {
    initial: {},
  })
  const [goUpsellMemory, updateGoUpsellMemory] = storage.memory<{ lastSeenAt?: number; dontShow?: boolean }>(
    "go-upsell",
    { initial: {} },
  )
  const handledLimits = new Set<string>()
  if (!embedded()) useUsageAlerts(currentSessionID)
  let sessionDisposed = false
  onCleanup(() => {
    sessionDisposed = true
  })
  // Restore the prompt when the free allowance, an OpenCode Go limit or Go's standing stops it, and offer OpenCode Go on
  // the first free allowance hit in a day.
  onCleanup(
    data.on("session.step.failed", async (event) => {
      const type = event.data.error.type
      if (event.data.sessionID !== currentSessionID()) return
      if (type !== "provider.free-limit" && type !== "provider.go-limit" && type !== "provider.go-access") return
      if (handledLimits.has(event.data.assistantMessageID)) return
      handledLimits.add(event.data.assistantMessageID)
      const empty = (ref: PromptRef | undefined): ref is PromptRef =>
        !!ref &&
        !ref.current.text.trim() &&
        !ref.current.files?.length &&
        !ref.current.agents?.length &&
        !ref.current.skills?.length &&
        !ref.current.pasted.length
      if (!empty(prompt())) return
      const list = messages()
      const end = list.findIndex((item) => item.id === event.data.assistantMessageID)
      let recalled: SessionMessageUser | undefined
      for (let i = end - 1; i >= 0 && !recalled; i--) {
        const item = list[i]
        if (!item || item.type === "shell" || item.type === "idle") break
        if (item.type === "user" && !data.session.input.has(currentSessionID(), item.id)) recalled = item
      }
      const restored = recalled
        ? await restorePrompt(recalled).catch((error) => {
            toast.show({ message: errorMessage(error), variant: "error", duration: 5000 })
            return null
          })
        : undefined
      // Media refs load before the prompt comes back; typing or a shell command meanwhile keeps it and skips the offer.
      if (restored === null || sessionDisposed || currentSessionID() !== event.data.sessionID) return
      const current = prompt()
      if (!empty(current) || current.mode !== "normal") return
      if (restored) current.set(restored)
      if (type !== "provider.free-limit" || dialog.stack.length > 0) return
      if (goUpsell.dontShow || goUpsellMemory.dontShow) return
      const now = Date.now()
      const seen = Math.max(goUpsell.lastSeenAt ?? 0, goUpsellMemory.lastSeenAt ?? 0)
      if (seen > 0 && now - seen < 86_400_000) return
      const expectedText = current.current.text
      const expectedFiles = current.current.files?.length ?? 0
      const expectedAgents = current.current.agents?.length ?? 0
      const expectedSkills = current.current.skills?.length ?? 0
      const expectedPasted = current.current.pasted.length
      const hasRecalledPrompt = () => {
        const active = prompt()
        return Boolean(
          !sessionDisposed &&
            currentSessionID() === event.data.sessionID &&
            active &&
            active.current.text === expectedText &&
            (active.current.files?.length ?? 0) === expectedFiles &&
            (active.current.agents?.length ?? 0) === expectedAgents &&
            (active.current.skills?.length ?? 0) === expectedSkills &&
            active.current.pasted.length === expectedPasted,
        )
      }
      const canOpen = () =>
        Boolean(hasRecalledPrompt() && dialog.stack.length === 0 && !goUpsell.dontShow && !goUpsellMemory.dontShow)
      const previousSeen = goUpsellMemory.lastSeenAt
      updateGoUpsellMemory((draft) => {
        draft.lastSeenAt = now
      })
      let claimed = false
      void updateGoUpsell((draft) => {
        if (draft.dontShow) {
          updateGoUpsellMemory((mem) => {
            mem.dontShow = true
            mem.lastSeenAt = draft.lastSeenAt ?? previousSeen
          })
          return
        }
        if ((draft.lastSeenAt ?? 0) > 0 && now - (draft.lastSeenAt ?? 0) < 86_400_000) {
          updateGoUpsellMemory((mem) => {
            mem.lastSeenAt = draft.lastSeenAt
          })
          return
        }
        if (!canOpen()) {
          updateGoUpsellMemory((mem) => {
            mem.lastSeenAt = previousSeen
          })
          return
        }
        draft.lastSeenAt = now
        claimed = true
      })
        .catch(() => {
          claimed = true
        })
        .then(() => {
          if (!claimed || !canOpen()) return
          dialog.replace(() => (
            <DialogGoUpsell
              canContinue={hasRecalledPrompt}
              onDontShowAgain={() => {
                updateGoUpsellMemory((draft) => {
                  draft.dontShow = true
                })
                void updateGoUpsell((draft) => {
                  draft.dontShow = true
                }).catch(() => undefined)
              }}
              onSubscribe={() => {
                prompt()?.submit()
              }}
            />
          ))
        })
    }),
  )
  const runPendingAction = createSingleFlight<string>()
  // Uses the captured sessionID: after an await, route.sessionID may already name another tab, or none.
  const requestPending = async (action: PendingAction, inboxID: string, failureLabel?: string) => {
    const request =
      action === "steer"
        ? client.api.session.inbox.update({ sessionID, inboxID, delivery: "steer" })
        : action === "queue"
          ? client.api.session.inbox.update({ sessionID, inboxID, delivery: "queue" })
          : client.api.session.inbox.cancel({ sessionID, inboxID })
    const error = await request.then(
      () => undefined,
      (error) => error,
    )
    if (!error) return true
    const label = failureLabel ?? (action === "cancel" ? "delete" : action)
    toast.show({ title: `Failed to ${label} pending prompt`, message: errorMessage(error), variant: "error" })
    return false
  }
  const mutatePending = async (action: PendingAction, inboxID: string) =>
    (await runPendingAction(inboxID, () => requestPending(action, inboxID))) ?? false
  // The cancel releases blobs nothing else references, so media refs load into the draft first. Resolves with the
  // composer it wrote to, if any, once the prompt is back; undefined if the cancel failed or was already running.
  const undoPending = (inboxID: string, message: ProjectedPrompt, failureLabel?: string) =>
    runPendingAction(inboxID, async () => {
      const restored = await restorePrompt(message)
      if (!(await requestPending("cancel", inboxID, failureLabel))) return
      return { composer: appendToSessionPrompt(sessionID, restored, renderer.widthMethod, { redoable: false }) }
    })
  const openQueuedPrompts = () =>
    dialog.replace(() => (
      <DialogSelect
        title="Queued prompts"
        searchInTitle
        titlePlaceholder="Search queued prompts"
        options={queuedPrompts().map((prompt, index) => ({
          title: prompt.text,
          value: prompt.id,
          footer: `${index + 1} of ${queuedPrompts().length}`,
        }))}
        onSelect={(option) => {
          void mutatePending("steer", option.value).then((steered) => {
            if (steered) dialog.clear()
          })
        }}
        actions={[
          {
            command: "queued_prompt.delete",
            title: "delete",
            onTrigger: (option) => {
              const last = queuedPrompts().length === 1
              void mutatePending("cancel", option.value).then((cancelled) => {
                if (cancelled && last) dialog.clear()
              })
            },
          },
          {
            command: "queued_prompt.undo",
            title: "undo",
            onTrigger: (option) => {
              const target = prompt()
              const queued = queuedPrompts().find((item) => item.id === option.value)
              if (!target || !queued) return
              if (target.mode === "shell" && target.current.text) {
                toast.show({ message: "Leave shell mode before undoing a queued prompt", variant: "error" })
                return
              }
              void undoPending(queued.id, queued.payload, "undo")
                .then((undone) => {
                  if (!undone || sessionDisposed) return
                  dialog.clear()
                  undone.composer?.focus()
                })
                .catch((error) =>
                  toast.show({
                    title: "Failed to undo pending prompt",
                    message: errorMessage(error),
                    variant: "error",
                  }),
                )
            },
          },
        ]}
        footerHints={[{ title: "steer", label: "enter", group: "primary" }]}
      />
    ))
  const alignMessage = (messageID: string, top: number) => {
    scroll.stickyScroll = false
    setNavigationMessage(messageID)
    updateAwayFromBottom()
    setNavigationSlack(
      messageNavigationSlack({
        top,
        viewportHeight: scroll.viewport.height,
        scrollHeight: scroll.scrollHeight,
        currentSlack: scroll.getRenderable(slackID)?.height ?? 0,
      }),
    )
    afterLayout(() => {
      if (navigationMessage() !== messageID) return
      scroll.scrollTo(top)
    })
  }

  const scrollToMessage = (direction: "next" | "prev", dialog: ReturnType<typeof useDialog>, userOnly = false) =>
    ensureAllRows(() => {
      const target = findMessageBoundary({
        direction,
        children: anchors.messagePositions(),
        messages: messages(),
        scrollTop: scroll.scrollTop,
        viewportY: scroll.viewport.y,
        currentID: navigationMessage(),
        userOnly,
      })

      if (target) {
        jumpToMessage(target.id)
        dialog.clear()
        return
      }
      if (direction === "prev" && hasMoreHistory(currentSessionID())) {
        prependHistory(0, () => scrollToMessage(direction, dialog, userOnly))
        return
      }
      dialog.clear()
    })

  const jumpToMessage = (messageID: string) =>
    ensureAllRows(() => {
      const child = anchors.forMessage(messageID)
      if (!child) return
      const y = scroll.scrollTop + child.node.y - scroll.viewport.y
      const message = data.session.message.get(currentSessionID(), messageID)
      alignMessage(messageID, Math.max(0, y - (message?.type === "assistant" ? 1 : 0)))
    })

  // Find, like the web app's: plain case-insensitive text over the loaded prompts and assistant
  // text. A new query selects the first match; a selected match that goes away falls back to it.
  const findEnabled = useSessionFindExperiment()
  const [findOpen, setFindOpen] = createSignal(false)
  const [findFocus, setFindFocus] = createSignal(0)
  const [findQuery, setFindQuery] = createSignal("")
  const [findSelected, setFindSelected] = createSignal<FindMatch>()
  const findActivePattern = createMemo(() => (findOpen() ? findPattern(findQuery()) : undefined), undefined, {
    equals: (previous, next) => previous?.source === next?.source,
  })
  // How many matches each rendered part shows, which can differ from its source.
  const [findShown, setFindShown] = createStore<Record<string, { source: string; text: string; count: number }>>({})
  const findList = createMemo(() => {
    const pattern = findActivePattern()
    if (!pattern) return []
    return findMatches(
      findParts(rows, (messageID) => data.session.message.get(currentSessionID(), messageID)),
      pattern,
      (part) => {
        const shown = findShown[`${part.messageID}:${part.partID}`]
        return shown?.source === pattern.source && shown.text === part.text ? shown.count : undefined
      },
    )
  })
  const findIndex = createMemo(() => Math.max(0, findList().findIndex((match) => sameFindMatch(match, findSelected()))))
  const findCurrent = () => findList()[findIndex()]
  // The match a reveal is waiting for, and where a part last rendered the current match.
  let findSeek: FindMatch | undefined
  let findSpot: { match: FindMatch; pattern: RegExp; row: () => number | undefined } | undefined

  // Every row mounts, so each part counts what it shows, even when no source has a match.
  const revealFind = (match: FindMatch | undefined) => {
    findSeek = match
    setFoundMessage(match?.messageID)
    // A summary that unfolds for its match has rows only after the next layout.
    if (findActivePattern()) ensureAllRows(() => match && afterLayout(() => locateFind(match)))
  }
  const locateFind = (match: FindMatch) => {
    if (findSeek !== match || !scroll || scroll.isDestroyed) return
    const spot = findSpot
    const row =
      spot && sameFindMatch(spot.match, match) && spot.pattern === findActivePattern() ? spot.row() : undefined
    if (row !== undefined) {
      findSeek = undefined
      centerFind(match.messageID, row)
      return
    }
    // Until the match's block paints and reports its row, bring the part on screen.
    const anchor = anchors.get({ type: "part", ref: { messageID: match.messageID, partID: match.partID } })
    if (!anchor) return
    const viewport = scroll.viewport
    if (anchor.node.y + anchor.node.height > viewport.y && anchor.node.y < viewport.y + viewport.height) return
    centerFind(match.messageID, anchor.node.y)
  }
  const centerFind = (messageID: string, y: number) => {
    const slack = scroll.getRenderable(slackID)?.height ?? 0
    const top = scroll.scrollTop + y - scroll.viewport.y - Math.floor(scroll.viewport.height / 2)
    alignMessage(messageID, Math.max(0, Math.min(top, scroll.scrollHeight - slack - scroll.viewport.height)))
  }
  const searchFind = (value: string) => {
    const previous = findActivePattern()
    batch(() => {
      setFindQuery(value)
      // Whitespace or case changes keep the current match.
      if (findActivePattern() === previous) return
      setFindSelected(undefined)
      revealFind(findCurrent())
    })
  }
  const moveFind = (delta: 1 | -1) => {
    const list = findList()
    if (list.length === 0) return
    const next = list[(findIndex() + delta + list.length) % list.length]
    batch(() => {
      setFindSelected(next)
      revealFind(next)
    })
  }
  // Parts recount once they render, which can change the current match without a key press.
  createEffect(
    on(
      findCurrent,
      (match, previous) => {
        if (!sameFindMatch(match, previous) && !sameFindMatch(match, findSeek)) revealFind(match)
      },
      { defer: true },
    ),
  )
  // The prompt refocuses itself once it is visible again.
  const closeFind = () => {
    findSeek = undefined
    const found = foundMessage()
    batch(() => {
      setFoundMessage(undefined)
      // A summary that only Find held open stays open, so its match stays on screen.
      if (found && compactionFolded(found)) sessionTabs.setGroupExpanded(sessionID, found, true)
      setFindOpen(false)
      setFindQuery("")
      setFindSelected(undefined)
      setFindShown(reconcile({}))
    })
  }
  // Find lives in the prompt's place, so a permission, form or composer that replaces the prompt closes it.
  createEffect(
    on(prompt, (ref) => {
      if (!ref && findOpen()) closeFind()
    }),
  )

  const setGroupExpanded = (id: string, expanded: boolean, anchor?: Renderable | null) => {
    // The reader's choice wins over Find's until it comes to another match.
    if (foundMessage() === id) setFoundMessage(undefined)
    const last = rows.findLast((row) => row.type !== "assistant-footer" && row.type !== "turn-usage")
    const compaction = last?.type === "message" && last.messageID === id
    // Find and message jumps keep their message at the bottom too, where the toggle ends them as a scroll does.
    if (compaction && !navigationSlack()) setNavigationMessage(undefined)
    // A group that ends the transcript would open off screen while the reader follows the bottom.
    const following = (compaction || (last?.type === "group" && groupID(last, 0) === id)) && !isAwayFromBottom()
    // A compaction that opens there reads from its start, and one closed from inside goes back to its line.
    const top = !!anchor && (anchor.y < scroll.viewport.y || (following && compaction && expanded))
    if (top) scroll.scrollChildIntoView(anchor, { align: "start" })
    // Keeps the toggled disclosure's header on its viewport row through the next layout.
    if (anchor && !top && !following) afterLayout(scroll.anchor(anchor))
    sessionTabs.setGroupExpanded(sessionID, id, expanded)
    // The body can leave the bottom below the view without a scroll event.
    afterLayout(updateAwayFromBottom)
  }
  // A summary also folds when it completes or verbosity drops. Its line is what is left of the place of a reader inside
  // it, and one below it keeps their own.
  createEffect(
    on(
      () => messages().flatMap((item) => (item.type === "compaction" && compactionFolded(item.id) ? [item.id] : [])),
      (folded, before) => {
        const closed = folded.filter((id) => before && !before.includes(id))
        // Find is on its way to another match, and a reader who follows the end stays there.
        if (!closed.length || findSeek || !scroll || scroll.isDestroyed || !isAwayFromBottom()) return
        // The last layout still has the summary open.
        const top = scroll.viewport.y
        const node = scroll.getChildren().find((node) => node.y < top && node.y + node.height > top)
        if (node && closed.some((id) => anchors.forMessage(id)?.node === node))
          return scroll.scrollChildIntoView(node, { align: "start" })
        pinAbove()
      },
    ),
  )
  /** The lowest compaction on screen with a summary to fold. */
  const shownCompaction = () => {
    if (!scroll || scroll.isDestroyed) return
    const nodes = scroll.getChildren()
    return visibleRows()
      .flatMap((row, index) => {
        const node = nodes[index]
        if (row.type !== "message" || !node || !compactionFolds(row.messageID)) return []
        if (node.y + node.height <= scroll.viewport.y || node.y >= scroll.viewport.y + scroll.viewport.height) return []
        return [{ id: row.messageID, node }]
      })
      .at(-1)
  }

  function toBottom() {
    clearMessageNavigation()
    ensureAllRowsPending = undefined
    if (awayTimer) clearTimeout(awayTimer)
    awayTimer = undefined
    setAwayFromBottom(false)
    sessionTabs.setScrollAnchor(currentSessionID(), undefined)
    setHiddenRows(undefined)
    setVisibleRowsEnd(undefined)
    setTimeout(() => {
      if (!scroll || scroll.isDestroyed) return
      scroll.stickyScroll = true
      scroll.scrollTo(scroll.scrollHeight)
    }, 50)
  }

  function moveTranscript(delta: number) {
    clearMessageNavigation()
    if (delta < 0 && revealOlderRows(delta)) {
      dialog.clear()
      return
    }
    if (delta > 0 && revealNewerRows(delta)) {
      dialog.clear()
      return
    }
    scroll.scrollBy(delta)
    updateAwayFromBottom()
    dialog.clear()
  }

  const globalCommands = [
    {
      id: "session.page.up",
      title: "Page up",
      group: "Session",
      palette: undefined,
      run: () => moveTranscript(-scroll.height),
    },
    {
      id: "session.page.down",
      title: "Page down",
      group: "Session",
      palette: undefined,
      run: () => moveTranscript(scroll.height),
    },
    {
      id: "session.line.up",
      title: "Line up",
      group: "Session",
      palette: undefined,
      run: () => moveTranscript(-1),
    },
    {
      id: "session.line.down",
      title: "Line down",
      group: "Session",
      palette: undefined,
      run: () => moveTranscript(1),
    },
    {
      id: "session.half.page.up",
      title: "Half page up",
      group: "Session",
      palette: undefined,
      run: () => moveTranscript(-scroll.height / 2),
    },
    {
      id: "session.half.page.down",
      title: "Half page down",
      group: "Session",
      palette: undefined,
      run: () => moveTranscript(scroll.height / 2),
    },
  ]

  const baseAndUnfocusedCommands = [
    {
      id: "session.first",
      title: "First message",
      group: "Session",
      palette: undefined,
      run: () => {
        if (firstJump()) return
        clearMessageNavigation()
        const request = new AbortController()
        const cancel = () => request.abort()
        setFirstJump(() => cancel)
        const start = () => {
          if (firstJump() !== cancel || scroll.isDestroyed) return
          if (revealingOlderRows || revealingNewerRows || ensureAllRowsPending) return afterLayout(start)
          const previous = { start: hiddenRows(), end: visibleRowsEnd() }
          const restore = () => {
            cancel()
            batch(() => {
              setHiddenRows(previous.start)
              setVisibleRowsEnd(previous.end)
            })
          }
          const commit = () => {
            if (firstJump() !== restore || scroll.isDestroyed) return
            scroll.stickyScroll = false
            batch(() => {
              setHiddenRows(0)
              setVisibleRowsEnd(TRANSCRIPT_BACKFILL_CHUNK)
              setFirstJump(() => cancel)
            })
          }
          // Pin both ends until the head budget commits in the same batch as history.
          batch(() => {
            setFirstJump(() => restore)
            setHiddenRows(hidden())
            setVisibleRowsEnd(visibleEnd())
          })
          void data.session.message
            .loadMore(currentSessionID(), {
              all: true,
              signal: request.signal,
              beforePublish: commit,
            })
            .then(
              () => {
                commit()
                if (firstJump() !== cancel || scroll.isDestroyed) return
                if (rows.length <= TRANSCRIPT_BACKFILL_CHUNK) setVisibleRowsEnd(undefined)
                scroll.scrollTo(0)
                afterLayout(() => {
                  if (firstJump() !== cancel) return
                  scroll.scrollTo(0)
                  setFirstJump(undefined)
                  updateAwayFromBottom()
                })
              },
              (error) => {
                if (firstJump() !== restore || scroll.isDestroyed) return
                clearMessageNavigation()
                toast.error(error)
                updateAwayFromBottom()
              },
            )
        }
        prependHistory.after(start)
        dialog.clear()
      },
    },
    {
      id: "session.last",
      title: "Last message",
      group: "Session",
      palette: undefined,
      run: () => {
        toBottom()
        dialog.clear()
      },
    },
  ]

  const baseCommands = createMemo(() => [
    {
      title: "Rename session",
      id: "session.rename",
      group: "Session",
      slash: { name: "rename", arguments: true as const },
      run: (input?: string) => {
        if (input === undefined) return DialogSessionRename.show(dialog, currentSessionID(), session()?.title)
        const title = input.trim()
        void (
          title
            ? client.api.session.update({ sessionID: currentSessionID(), title })
            : data.session.title.generate(currentSessionID())
        ).catch((error) => toast.error(error))
      },
    },
    {
      title: "Jump to message",
      id: "session.timeline",
      group: "Session",
      slash: { name: "timeline" },
      run: () => {
        const id = currentSessionID()
        dialog.replace(() => (
          <DialogTimeline
            sessionID={id}
            onMove={jumpToMessage}
            beforePublish={() => {
              if (currentSessionID() !== id) return
              pinAbove()
              if (hiddenRows() === undefined) return
              const start = hidden()
              const window = { oldest: messages()[0]?.id, first: rows[start], start, end: visibleRowsEnd() }
              pendingWindow = window
              queueMicrotask(() => {
                if (pendingWindow === window) pendingWindow = undefined
              })
            }}
          />
        ))
      },
    },
    {
      title: "Find in session",
      id: "session.find",
      group: "Session",
      enabled: findEnabled() && !!prompt(),
      slash: { name: "find" },
      run: () => {
        dialog.clear()
        batch(() => {
          setFindOpen(true)
          setFindFocus((count) => count + 1)
        })
      },
    },
    {
      title: "Fork session",
      id: "session.fork",
      group: "Session",
      slash: { name: "fork" },
      run: () => {
        dialog.replace(() => (
          <DialogFork
            sessionID={currentSessionID()}
            onMove={(messageID) => {
              if (!messageID) return
              jumpToMessage(messageID)
            }}
          />
        ))
      },
    },
    {
      title: "Compact session",
      id: "session.compact",
      group: "Session",
      slash: {
        name: "compact",
      },
      run: () => {
        const selection = local.model.current()
        void data.session
          .compact({
            sessionID: currentSessionID(),
            model: selection
              ? {
                  providerID: selection.providerID,
                  id: selection.modelID,
                  variant: local.model.variant.current(),
                }
              : undefined,
          })
          .catch((error) => toast.show({ message: errorMessage(error), variant: "error" }))
        dialog.clear()
      },
    },
    {
      title: "Undo previous message",
      id: "session.undo",
      group: "Session",
      slash: { name: "undo" },
      run: () => {
        const message = messagesBeforeRevert().findLast(
          (message): message is SessionMessageUser => message.type === "user" && !!message.text.trim(),
        )
        if (!message) {
          toast.show({ message: "Nothing to undo", variant: "error", duration: 3000 })
          dialog.clear()
          return
        }
        const undo = pendingDeliveries().has(message.id)
          ? undoPending(message.id, message)
          : (async () => {
              const restored = await restorePrompt(message)
              await client.api.session.interrupt({ sessionID })
              await client.api.experimental.session.wait({ sessionID })
              await client.api.session.revert.stage({ sessionID, messageID: message.id })
              appendToSessionPrompt(sessionID, restored, renderer.widthMethod)
            })()
        void undo.catch((error) => toast.show({ message: errorMessage(error), variant: "error", duration: 5000 }))
        dialog.clear()
      },
    },
    {
      title: "Redo",
      id: "session.redo",
      group: "Session",
      enabled: !!session()?.revert?.messageID,
      slash: { name: "redo" },
      run: () => {
        void (async () => {
          const error = await client.api.session.revert.clear({ sessionID }).then(
            () => undefined,
            (error) => error,
          )
          if (error) toast.show({ message: errorMessage(error), variant: "error", duration: 5000 })
          if (!error) clearRestoredSessionPrompt(sessionID, renderer.widthMethod)
          dialog.clear()
        })()
      },
    },
    {
      title: (() => {
        const next = nextThinkingMode(thinkingMode())
        if (next === "hide") return "Collapse thinking"
        return "Expand thinking"
      })(),
      id: "session.toggle.thinking",
      group: "Session",
      palette: undefined,
      run: () => {
        void configState
          .update((draft) => {
            draft.session = { ...draft.session, thinking: nextThinkingMode(thinkingMode()) }
          })
          .catch(toast.error)
        dialog.clear()
      },
    },
    {
      title: "Toggle session scrollbar",
      id: "session.toggle.scrollbar",
      group: "Session",
      palette: undefined,
      run: () => {
        void configState
          .update((draft) => {
            draft.session = { ...draft.session, scrollbar: !showScrollbar() }
          })
          .catch(toast.error)
        dialog.clear()
      },
    },
    {
      title: groupExploration() ? "Show tool calls individually" : "Group related tool calls",
      id: "session.toggle.exploration_grouping",
      group: "Session",
      palette: undefined,
      run: () => {
        void configState
          .update((draft) => {
            draft.session = { ...draft.session, grouping: groupExploration() ? "none" : "auto" }
          })
          .catch(toast.error)
        dialog.clear()
      },
    },
    {
      title: `Verbosity: ${Locale.titlecase(verbosity())}`,
      id: "session.verbosity.cycle",
      group: "Session",
      run: () => {
        const levels = ["low", "medium", "high"] as const
        const next = levels[(levels.indexOf(verbosity()) + 1) % levels.length]
        void configState
          .update((draft) => {
            draft.session = { ...draft.session, verbosity: next }
          })
          .catch(toast.error)
        dialog.clear()
      },
    },
    {
      title: "Toggle compaction summary",
      id: "session.compaction.toggle",
      group: "Session",
      enabled: () => shownCompaction() !== undefined,
      run: () => {
        const shown = shownCompaction()
        if (shown) setGroupExpanded(shown.id, !groupExpanded(shown.id, "compaction"), shown.node)
        dialog.clear()
      },
    },
    {
      title: "Jump to last user message",
      id: "session.messages_last_user",
      group: "Session",
      palette: undefined,
      run: () => {
        const messages = data.session.message.list(currentSessionID())
        if (!messages || !messages.length) return

        // Find the most recent user message with non-ignored, non-synthetic text parts
        for (let i = messages.length - 1; i >= 0; i--) {
          const message = messages[i]
          if (!message || message.type !== "user" || !message.text.trim()) continue
          {
            jumpToMessage(message.id)
            break
          }
        }
      },
    },
    {
      title: "Next message",
      id: "session.message.next",
      group: "Session",
      palette: undefined,
      run: () => scrollToMessage("next", dialog),
    },
    {
      title: "Previous message",
      id: "session.message.previous",
      group: "Session",
      palette: undefined,
      run: () => scrollToMessage("prev", dialog),
    },
    {
      title: "Next user message",
      id: "session.message.user.next",
      group: "Session",
      palette: undefined,
      run: () => scrollToMessage("next", dialog, true),
    },
    {
      title: "Previous user message",
      id: "session.message.user.previous",
      group: "Session",
      palette: undefined,
      run: () => scrollToMessage("prev", dialog, true),
    },
    {
      title: "Copy last assistant message",
      id: "messages.copy",
      group: "Session",
      slash: {
        name: "copy",
      },
      run: () => {
        const lastAssistantMessage = messagesBeforeRevert().findLast(
          (msg) => msg.type === "assistant" || (msg.type === "compaction" && msg.status === "completed" && msg.summary.trim() !== ""),
        )
        if (!lastAssistantMessage) {
          toast.show({ message: "No assistant messages found", variant: "error" })
          dialog.clear()
          return
        }

        const text =
          lastAssistantMessage.type === "assistant"
            ? lastAssistantMessage.content
                .filter((part) => part.type === "text")
                .map((part) => part.text)
                .join("\n")
                .trim()
            : lastAssistantMessage.type === "compaction" && lastAssistantMessage.status === "completed"
              ? lastAssistantMessage.summary.trim()
              : ""
        if (!text) {
          toast.show({
            message: "No text content found in last assistant message",
            variant: "error",
          })
          dialog.clear()
          return
        }

        clipboard
          .write(text)
          .then(() => toast.show({ message: "Message copied to clipboard!", variant: "success" }))
          .catch(() => toast.show({ message: "Failed to copy to clipboard", variant: "error" }))
        dialog.clear()
      },
    },
    {
      title: "Copy session ID",
      id: "session.copy.id",
      group: "Session",
      run: () => {
        clipboard
          .write(currentSessionID())
          .then(() => toast.show({ message: "Session ID copied to clipboard!", variant: "success" }))
          .catch(() => toast.show({ message: "Failed to copy session ID", variant: "error" }))
        dialog.clear()
      },
    },
    {
      title: "Copy session transcript",
      id: "session.copy",
      group: "Session",
      run: async () => {
        try {
          const sessionData = session()
          if (!sessionData) return
          const transcript = await client.api.experimental.session.export({ sessionID: sessionData.id })
          const content = formatSessionTranscript(transcript.info, transcript.messages, true)
          await clipboard.write(content)
          toast.show({ message: "Session transcript copied to clipboard!", variant: "success" })
        } catch {
          toast.show({ message: "Failed to copy session transcript", variant: "error" })
        }
        dialog.clear()
      },
    },
    {
      title: "Export session transcript",
      id: "session.export",
      group: "Session",
      slash: {
        name: "export",
      },
      run: async () => {
        try {
          const sessionData = session()
          if (!sessionData) return

          const options = await DialogExportOptions.show(dialog, true)

          if (options === null) return

          const transcript = await client.api.experimental.session.export({
            sessionID: sessionData.id,
            sanitize: options.format === "json" ? options.sanitize : undefined,
          })
          const content =
            options.format === "markdown"
              ? formatSessionTranscript(transcript.info, transcript.messages, options.thinking, options.tools)
              : JSON.stringify(transcript, null, 2) + EOL

          if (options.action === "copy") {
            await clipboard.write(content)
            dialog.clear()
            toast.show({ message: "Copied to clipboard", variant: "success" })
            return
          }

          const filepath = path.join(
            options.location === "temp" ? tmpdir() : paths.cwd,
            `session-${crypto.randomUUID()}.${options.format === "markdown" ? "md" : "json"}`,
          )
          await writeExport(filepath, content)
          await DialogExportResult.show(dialog, filepath)
        } catch {
          toast.show({ message: "Failed to export session", variant: "error" })
        }
        dialog.clear()
      },
    },
    {
      title: "Background blocking tools",
      id: "session.background",
      group: "Session",
      palette: undefined,
      run: () => {
        void client.api.session.background({ sessionID: currentSessionID() })
        dialog.clear()
      },
    },
    {
      title: "Toggle subagent picker",
      id: "session.child.first",
      group: "Session",
      run: (tab?: string) => {
        if (tab === "shell" || tab === "subagents" || tab === "jobs") setComposer({ open: true, tab })
        else if (composer.open || session()?.parentID) setComposer("open", false)
        else setComposer({ open: true, tab: openingTab() })
        dialog.clear()
      },
    },
    {
      title: "View media",
      id: "session.media.view",
      group: "Session",
      enabled: gallery().length > 0,
      run: () => {
        dialog.clear()
        const view = viewerMedia(gallery())
        media.openViewer(view.items, view.index)
      },
    },
    {
      title: "View queued prompts",
      id: "session.queued_prompts",
      group: "Prompt",
      enabled: queuedPrompts().length > 0,
      run: openQueuedPrompts,
    },
    {
      title: "Go to parent session",
      id: "session.parent",
      group: "Session",
      palette: undefined,
      enabled: !!session()?.parentID,
      run: () => {
        const parentID = session()?.parentID
        if (parentID) {
          navigate({
            type: "session",
            sessionID: parentID,
          })
        }
        dialog.clear()
      },
    },
  ])

  const commands = createMemo(() =>
    [...globalCommands, ...baseAndUnfocusedCommands, ...baseCommands()].map(
      (command) =>
        ({
          bind: false,
          palette: true as const,
          ...command,
        }) satisfies KeymapCommand,
    ),
  )

  Keymap.createLayer(() => ({
    mode: "global",
    commands: commands(),
  }))

  // Scrolling stays off while the media viewer covers the transcript.
  Keymap.createLayer(() => ({
    mode: "global",
    enabled: () => !media.viewer(),
    bindings: globalCommands.map((command) => command.id),
  }))

  Keymap.createLayer(() => ({
    mode: "composer",
    enabled: () => renderer.currentFocusedEditor === null,
    bindings: baseAndUnfocusedCommands.map((command) => command.id),
  }))

  // Esc interrupts a running thread, so it only goes back once the thread is idle and Find is closed.
  Keymap.createLayer(() => ({
    enabled: () => !!mainSessionID() && !sideRunning() && !disabled() && !findOpen(),
    commands: [{ id: "session.side.back", title: "Back to main session", group: "Session", run: backToMain }],
  }))

  Keymap.createLayer(() => ({
    bindings: [...baseAndUnfocusedCommands, ...baseCommands()].map((command) => command.id),
  }))

  createEffect(
    on(
      () => currentSessionID(),
      () => {
        setComposer("open", false)
        clearMessageNavigation()
      },
    ),
  )

  // Memoized per axis so width readers do not re-run on height-only resizes
  // (dimensions() is one object signal with identity equality) and vice versa.
  const terminalWidth = createMemo(() => dimensions().width)
  const terminalHeight = createMemo(() => dimensions().height)

  return (
    <context.Provider
      value={{
        anchors,
        groupExpanded,
        setGroupExpanded,
        get width() {
          return contentWidth()
        },
        terminal: {
          get width() {
            return terminalWidth()
          },
          get height() {
            return terminalHeight()
          },
        },
        sessionID: currentSessionID(),
        raised: docked,
        thinkingMode,
        markdownMode,
        groupExploration,
        diffWrapMode,
        models,
        messageIndex: (messageID) => messageIndexes().get(messageID),
        legacyTurns: legacy,
        config,
        mutatePending,
        pendingDelivery: (inboxID) => pendingDeliveries().get(inboxID),
        find: {
          pattern: findActivePattern,
          current: findCurrent,
          matches: (messageID) => findList().filter((match) => match.messageID === messageID).length,
          counted: (part, pattern, count) => {
            const key = `${part.messageID}:${part.partID}`
            const shown = findShown[key]
            if (shown?.source === pattern.source && shown.text === part.text && shown.count === count) return
            setFindShown(key, { source: pattern.source, text: part.text, count })
          },
          located: (match, row) => {
            const pattern = findActivePattern()
            if (!pattern) return
            findSpot = { match, pattern, row }
            const seek = findSeek
            if (seek && sameFindMatch(seek, match)) afterLayout(() => locateFind(seek))
          },
        },
        media: gallery,
      }}
    >
      <box flexDirection="row" flexGrow={1} minHeight={0}>
        <box
          flexGrow={1}
          minWidth={0}
          minHeight={0}
          paddingBottom={1}
          paddingLeft={paddingX()}
          paddingRight={paddingX()}
        >
          <Show when={session()}>
            <Show when={mainSessionID()}>
              {(main) => {
                const hintColor = () => (props.promptMuted ? theme.text.action.primary.disabled : theme.text.muted)
                const hintAttrs = () => (props.promptMuted ? TextAttributes.DIM : 0)
                const mainTitle = () => data.session.get(main())?.title ?? "main session"
                const subtitle = () => (docked() ? ` · ${session()?.title ?? "Side thread"}` : ` from ${mainTitle()}`)
                const onCloseClick = (event: MouseEvent) => {
                  if (event.button !== 0) return
                  event.stopPropagation()
                  backToMain()
                }
                return (
                  <box flexShrink={0} flexDirection="column" paddingTop={docked() ? 1 : 0} paddingBottom={1}>
                    <box
                      id={embedded() ? "btw-panel-header" : "btw-header"}
                      flexShrink={0}
                      flexDirection="row"
                      gap={1}
                      backgroundColor={docked() ? undefined : theme.background.raised.base}
                      border={docked() ? undefined : ["left"]}
                      borderColor={docked() ? undefined : sideColor()}
                      customBorderChars={docked() ? undefined : SplitBorder.customBorderChars}
                      paddingLeft={docked() ? 0 : 1}
                      paddingRight={docked() ? 0 : 1}
                    >
                      <box
                        flexDirection="row"
                        flexGrow={1}
                        minWidth={0}
                        onMouseUp={(event) => {
                          if (event.button !== 0 || !props.onOpenThreads) return
                          event.stopPropagation()
                          props.onOpenThreads()
                        }}
                      >
                        <text
                          fg={props.promptMuted ? theme.text.muted : sideColor()}
                          attributes={TextAttributes.BOLD}
                          flexShrink={0}
                          wrapMode="none"
                          selectable={false}
                        >
                          /btw
                        </text>
                        <text
                          fg={theme.text.muted}
                          wrapMode="none"
                          flexGrow={1}
                          minWidth={0}
                          truncate
                          selectable={false}
                        >
                          {subtitle()}
                        </text>
                      </box>
                      <Show when={props.onToggleFullscreen}>
                        {(toggle) => (
                          <text
                            fg={hintColor()}
                            attributes={hintAttrs()}
                            flexShrink={0}
                            wrapMode="none"
                            selectable={false}
                            onMouseUp={(event) => {
                              if (event.button !== 0) return
                              event.stopPropagation()
                              toggle()()
                            }}
                          >
                            {docked() ? "⤢" : "⤡"}
                          </text>
                        )}
                      </Show>
                      <Show
                        when={sideRunning()}
                        fallback={
                          <text
                            fg={props.promptMuted ? theme.text.action.primary.disabled : theme.text.base}
                            attributes={hintAttrs()}
                            flexShrink={0}
                            wrapMode="none"
                            selectable={false}
                            onMouseUp={onCloseClick}
                          >
                            <Show when={backShortcut()} fallback="×">
                              {(shortcut) => (
                                <>
                                  {shortcut() === "escape" ? "esc" : shortcut()}
                                  <span style={props.promptMuted ? {} : { fg: theme.text.muted }}>
                                    {` ${embedded() ? "close" : "back"}`}
                                  </span>
                                </>
                              )}
                            </Show>
                          </text>
                        }
                      >
                        <Show when={embedded() && focusLeftShortcut()}>
                          {(shortcut) => (
                            <text
                              fg={props.promptMuted ? theme.text.action.primary.disabled : theme.text.base}
                              attributes={hintAttrs()}
                              flexShrink={0}
                              wrapMode="none"
                              selectable={false}
                              onMouseUp={docked() ? undefined : onCloseClick}
                            >
                              {shortcut()}
                              <span style={props.promptMuted ? {} : { fg: theme.text.muted }}> main</span>
                            </text>
                          )}
                        </Show>
                        <text
                          fg={hintColor()}
                          attributes={hintAttrs()}
                          flexShrink={0}
                          wrapMode="none"
                          selectable={false}
                          onMouseUp={onCloseClick}
                        >
                          {embedded() ? "×" : "× back"}
                        </text>
                      </Show>
                    </box>
                  </box>
                )
              }}
            </Show>
            {/* Kept outside <scrollbox>: scroll.getChildren() is indexed 1:1 with visibleRows(), and a leading <Show> inserts an anchor node. */}
            <Show when={sideNotice() !== -1 && (copiedCount() > 0 || data.session.message.more(currentSessionID()))}>
              {(() => {
                const divider = createMemo(() => {
                  const raw = "context from main"
                  const width = Math.max(8, contentWidth())
                  const label = ` ${Locale.truncate(raw, Math.max(4, width - 6))} `
                  const rule = Math.max(1, Math.floor((width - label.length) / 2))
                  const right = Math.max(1, width - label.length - rule)
                  return `${"─".repeat(rule)}${label}${"─".repeat(right)}`
                })
                return (
                  <box flexShrink={0}>
                    <text fg={theme.text.muted} wrapMode="none" truncate>
                      {divider()}
                    </text>
                  </box>
                )
              })()}
            </Show>
            <box flexGrow={1} minHeight={0} position="relative">
              <scrollbox
                ref={(r) => {
                  scroll = r
                  props.scrollRef?.(r)
                  scroll.verticalScrollBar.on("change", updateAwayFromBottom)
                  scroll.content.on("resize", contentResized)
                }}
                viewportOptions={{
                  paddingRight: showScrollbar() ? 1 : 0,
                }}
                verticalScrollbarOptions={{
                  paddingLeft: 1,
                  visible: showScrollbar(),
                  trackOptions: {
                    backgroundColor: theme.decrease(theme.background.raised.base),
                    foregroundColor: theme.border.base,
                  },
                }}
                stickyScroll={!navigationMessage() && !navigationSlack()}
                stickyStart="bottom"
                // Rows never grow or shrink, so a change to one row lays out only that row.
                contentOptions={{ layoutMode: "list" }}
                flexGrow={1}
                scrollAcceleration={scrollAcceleration()}
                onMouseScroll={(event) => {
                  if (firstJump()) clearMessageNavigation()
                  if (event.scroll?.direction === "up" && revealOlderRows()) return
                  if (event.scroll?.direction === "down" && revealNewerRows()) return
                  updateAwayFromBottom()
                }}
              >
                <For each={visibleRows()}>
                  {(row, index) => (
                    <SessionRowView
                      row={row}
                      message={(messageID) => data.session.message.get(currentSessionID(), messageID)}
                      boundaryID={boundaries()[index() + hidden()]}
                    />
                  )}
                </For>
                <BackgroundToolHint messages={messages()} />
                <Show when={session()?.revert?.messageID}>
                  <RevertMessage
                    count={messagesFromRevert().filter((message) => message.type === "user").length}
                    files={session()!.revert!.files ?? []}
                  />
                </Show>
                <Show when={navigationSlack()}>
                  {(height) => <box id={slackID} height={height()} flexShrink={0} />}
                </Show>
              </scrollbox>
            </box>
            <box height={1} flexShrink={0} flexDirection="row" justifyContent="flex-end">
              <Show when={firstJump()}>
                <text fg={theme.text.feedback.info.base}>Loading session history…</text>
              </Show>
              <Show when={!firstJump() && awayFromBottom()}>
                <box
                  id={jumpID}
                  paddingLeft={1}
                  onMouseOver={() => setLatestHovered(true)}
                  onMouseOut={() => setLatestHovered(false)}
                  onMouseUp={toBottom}
                >
                  <text
                    fg={latestHovered() ? theme.text.action.secondary.hovered : theme.text.action.secondary.base}
                  >
                    Jump to latest ↓
                  </text>
                </box>
              </Show>
            </box>
            <box flexShrink={0}>
              <Show when={!composer.open && !disabled() && queuedPrompts().length > 0}>
                <QueuedPromptDock prompts={queuedPrompts()} onOpen={openQueuedPrompts} />
              </Show>
              <Slot path="session.composer.top" input={{ sessionID: currentSessionID() }} />
              <Composer
                sessionID={currentSessionID()}
                open={composerVisible()}
                defaultTab={composer.tab ?? (session()?.parentID ? "subagents" : undefined)}
                onClose={() => {
                  const parent = session()?.parentID
                  if (parent) {
                    navigate({ type: "session", sessionID: parent })
                    return
                  }
                  setComposer("open", false)
                }}
                terminals={props.terminals}
                visibleTerminalID={props.visibleTerminalID}
              />
              <Switch>
                <Match when={composerVisible()}>{null}</Match>
                <Match when={promptedPermissions().length > 0}>
                  <Show when={promptedPermission()?.id} keyed>
                    {(_) => {
                      const request = promptedPermission()
                      return request ? (
                        <PermissionPrompt
                          request={request}
                          directory={session()?.location.directory}
                          width={paneWidth()}
                          origin={
                            mainSessionID() && request.sessionID !== currentSessionID()
                              ? (data.session.get(request.sessionID)?.title ?? "main session")
                              : undefined
                          }
                        />
                      ) : null
                    }}
                  </Show>
                </Match>
                <Match when={forms().length > 0}>
                  <Show when={forms()[0]?.id} keyed>
                    {(_) => {
                      const form = forms()[0]
                      return form ? <FormPrompt form={form} /> : null
                    }}
                  </Show>
                </Match>
                <Match
                  when={
                    session() &&
                    currentLocation.error?.location.directory === session()!.location.directory
                  }
                >
                  <SessionLocationMissing
                    directory={session()!.location.directory}
                    projectID={session()!.projectID}
                    sessionID={currentSessionID()}
                  />
                </Match>
                <Match when={!disabled()}>
                  <Show when={findOpen()}>
                    <FindBar
                      query={findQuery()}
                      index={findIndex()}
                      count={findList().length}
                      focus={findFocus()}
                      onInput={searchFind}
                      onMove={moveFind}
                      onClose={closeFind}
                    />
                  </Show>
                  {/* Hidden rather than unmounted, so the draft, cursor and undo history survive Find. */}
                  <Prompt
                    visible={!findOpen()}
                    ref={bind}
                    muted={props.promptMuted}
                    onSubmit={() => {
                      if (config.session?.submit_scroll !== "keep") toBottom()
                    }}
                    onEmptySubmit={async () => {
                      const next = queuedPrompts()[0]
                      if (!next) return false
                      return mutatePending("steer", next.id)
                    }}
                    sessionID={currentSessionID()}
                    width={paneWidth()}
                    compact={docked()}
                    accent={mainSessionID() ? sideColor() : undefined}
                    agentLabel={mainSessionID() ? "/btw" : undefined}
                    placeholder={
                      mainSessionID()
                        ? paneWidth() >= 54
                          ? 'Ask a follow-up… "Tell the main agent to…"'
                          : "Ask a follow-up…"
                        : undefined
                    }
                  />
                </Match>
              </Switch>
            </box>
          </Show>
        </box>
      </box>
    </context.Provider>
  )
}

type SessionRowViewProps = {
  row: SessionRow
  message: (messageID: string) => SessionMessageInfo | undefined
  boundaryID?: string
}

function SessionRowView(props: SessionRowViewProps) {
  const data = useData()
  const [target, setTarget] = createSignal<BoxRenderable>()
  useEntryAnchor({
    entry: () => (props.row.type === "group" ? undefined : props.row),
    node: target,
  })
  return (
    <box ref={setTarget} id={sessionRowID(props.row, props.boundaryID)} marginTop={1} flexShrink={0}>
      <Switch>
        <Match when={props.row.type === "group" ? props.row : undefined}>
          {(row) => (
            <SessionGroupView
              row={row()}
              message={props.message}
              entry={(entry, images) => <SessionEntryView row={entry} message={props.message} images={images} />}
              images={(tools) => <ToolImages tools={tools()} />}
              running={(sessionID) => data.session.status(sessionID) === "running"}
            />
          )}
        </Match>
        <Match when={props.row.type !== "group" ? props.row : undefined}>
          {(row) => <SessionEntryView row={row()} message={props.message} />}
        </Match>
      </Switch>
    </box>
  )
}

function SessionEntryView(props: { row: SessionEntry; message: SessionRowViewProps["message"]; images?: boolean }) {
  return (
    <Switch>
      <Match when={props.row.type === "message" ? props.row : undefined}>
        {(row) => (
          <Show when={props.message(row().messageID)}>{(message) => <SessionMessageView message={message()} />}</Show>
        )}
      </Match>
      <Match when={props.row.type === "compaction-queued"}>
        <CompactionQueued />
      </Match>
      <Match when={props.row.type === "part" ? props.row : undefined}>
        {(row) => <SessionPartView partRef={row().ref} message={props.message} images={props.images} />}
      </Match>
      <Match when={props.row.type === "assistant-footer" ? props.row : undefined}>
        {(row) => (
          <Show when={props.message(row().messageID)}>
            {(message) => (
              <Show when={message().type === "assistant"}>
                <AssistantFooter message={message() as SessionMessageAssistant} />
              </Show>
            )}
          </Show>
        )}
      </Match>
      <Match when={props.row.type === "turn-usage" ? props.row : undefined}>
        {(row) => (
          <TurnTokenUsage messageIDs={row().messageIDs} previousCache={row().previousCache} message={props.message} />
        )}
      </Match>
    </Switch>
  )
}

function TurnTokenUsage(props: {
  messageIDs: string[]
  previousCache?: CacheUsage
  message: (messageID: string) => SessionMessageInfo | undefined
}) {
  const config = useConfig()
  const theme = useTheme()
  const renderer = useRenderer()
  // Collapsed by default: one summary line for the whole turn. Click to
  // open the full per-step table, click again to close.
  const [expanded, setExpanded] = createSignal(false)
  const [hover, setHover] = createSignal(false)
  const verbose = () => config.data.debug?.turn_tokens === "verbose"
  const steps = createMemo(() => {
    let previousCache = props.previousCache
    return props.messageIDs.flatMap((messageID) => {
      const message = props.message(messageID)
      if (message?.type !== "assistant" || !message.tokens) return []
      const total =
        message.tokens.input +
        message.tokens.output +
        message.tokens.reasoning +
        message.tokens.cache.read +
        message.tokens.cache.write
      if (total === 0) return []
      const newTokens = total - message.tokens.cache.read
      const cacheHit = SessionTurn.cacheHitPercent(message.tokens)
      const currentCache = { read: message.tokens.cache.read, model: message.model }
      const reuseDrop = cacheReuseDrop(previousCache, currentCache)
      previousCache = currentCache
      return [
        {
          finish: message.finish === "tool-calls" ? "tool-call" : (message.finish ?? "unknown"),
          tools: verbose() ? message.content.filter((part) => part.type === "tool") : [],
          newTokens,
          cached: message.tokens.cache.read,
          cacheHit: cacheHit === undefined ? "—" : `${cacheHit}%`,
          total,
          reuseDrop,
        },
      ]
    })
  })
  const columns = createMemo(() => ({
    step: Math.max("Step".length, ...steps().map((item) => item.finish.length)),
    newTokens: Math.max("New".length, ...steps().map((item) => item.newTokens.toLocaleString().length)),
    cached: Math.max("Cached".length, ...steps().map((item) => item.cached.toLocaleString().length)),
    cacheHit: Math.max("Hit".length, ...steps().map((item) => item.cacheHit.length)),
    total: Math.max("Total".length, ...steps().map((item) => item.total.toLocaleString().length)),
  }))
  const summary = createMemo(() => {
    const items = steps()
    const latest = items.at(-1)
    return {
      count: items.length,
      latestNewTokens: latest?.newTokens ?? 0,
      latestCached: latest?.cached ?? 0,
      latestCacheHit: latest?.cacheHit,
      latestTotal: latest?.total ?? 0,
      reuseDrops: items.filter((item) => item.reuseDrop !== undefined).length,
    }
  })
  return (
    <Show when={Boolean(config.data.debug?.turn_tokens) && steps().length > 0}>
      <box paddingLeft={3} flexDirection="column">
        <box
          flexDirection="row"
          onMouseOver={() => setHover(true)}
          onMouseOut={() => setHover(false)}
          onMouseUp={() => {
            if (renderer.getSelection()?.getSelectedText()) return
            setExpanded((value) => !value)
          }}
        >
          <text fg={hover() ? theme.text.base : theme.text.muted} wrapMode="none">
            <span>{expanded() ? "- " : "+ "}</span>
            <span style={{ attributes: TextAttributes.BOLD }}>Tokens</span>
            <span>
              : {summary().count} {summary().count === 1 ? "step" : "steps"} · latest:{" "}
              {summary().latestNewTokens.toLocaleString()} new · {summary().latestCached.toLocaleString()} cached
              {summary().latestCacheHit && summary().latestCacheHit !== "—" ? ` (${summary().latestCacheHit})` : ""} ·{" "}
              {summary().latestTotal.toLocaleString()} total
            </span>
            <Show when={summary().reuseDrops > 0}>
              <span style={{ fg: theme.text.feedback.warning.base }}>
                {" "}
                · ! {summary().reuseDrops} likely cache {summary().reuseDrops === 1 ? "bust" : "busts"}
              </span>
            </Show>
          </text>
        </box>
        <Show when={expanded()}>
          <box paddingLeft={INLINE_TOOL_ICON_WIDTH}>
            <text fg={theme.text.muted} attributes={TextAttributes.ITALIC}>
              {"Step".padEnd(columns().step + 2)}
              {"New".padStart(columns().newTokens)}
              {"  "}
              {"Cached".padStart(columns().cached)}
              {"  "}
              {"Hit".padStart(columns().cacheHit)}
              {"  "}
              {"Total".padStart(columns().total)}
            </text>
          </box>
          <For each={steps()}>
            {(item) => (
              <box paddingLeft={INLINE_TOOL_ICON_WIDTH} flexDirection="column">
                <text fg={verbose() && item.finish === "tool-call" ? undefined : theme.text.muted}>
                  {item.finish.padEnd(columns().step + 2)}
                  <span style={{ attributes: TextAttributes.BOLD }}>
                    {item.newTokens.toLocaleString().padStart(columns().newTokens)}
                  </span>
                  {"  "}
                  {item.cached.toLocaleString().padStart(columns().cached)}
                  {"  "}
                  {item.cacheHit.padStart(columns().cacheHit)}
                  {"  "}
                  {item.total.toLocaleString().padStart(columns().total)}
                </text>
                <TurnTokenToolCalls tools={item.tools} />
                <Show when={item.reuseDrop !== undefined}>
                  <text fg={theme.text.feedback.warning.base}>
                    ! Likely cache bust: {item.reuseDrop?.toLocaleString()} fewer cached tokens than the previous step
                  </text>
                </Show>
              </box>
            )}
          </For>
        </Show>
      </box>
    </Show>
  )
}

function TurnTokenToolCalls(props: { tools: SessionMessageAssistantTool[] }) {
  const theme = useTheme()
  const nameWidth = () => Math.max(0, ...props.tools.map((tool) => tool.name.length)) + 2
  return (
    <Show when={props.tools.length > 0}>
      <box paddingLeft={2} flexDirection="column">
        <For each={props.tools}>
          {(tool) => (
            <box flexDirection="row">
              <text width={nameWidth()} flexShrink={0} fg={theme.text.muted} attributes={TextAttributes.BOLD}>
                {tool.name}
              </text>
              <text fg={theme.text.muted} attributes={TextAttributes.DIM} wrapMode="word" flexGrow={1} minWidth={0}>
                {turnTokenToolSummary(tool)}
              </text>
            </box>
          )}
        </For>
      </box>
    </Show>
  )
}

function turnTokenToolSummary(tool: SessionMessageAssistantTool) {
  const data = tool.state.input
  if (typeof data === "string") return data
  const primaryKey = ["command", "id", "pattern", "url", "query", "path", "description", "code"].find(
    (key) => key in data,
  )
  const input = Object.entries(data).filter(([, value]) => ["string", "number", "boolean"].includes(typeof value))
  const primary = input.find(([key]) => key === primaryKey)?.[1]
  const details = input.filter(([key]) => key !== primaryKey).map(([key, value]) => `${key}: ${String(value)}`)
  return [primary === undefined ? "" : String(primary), ...details].filter(Boolean).join("  ")
}

function BackgroundToolHint(props: { messages: SessionMessageInfo[] }) {
  const theme = useTheme()
  const renderer = useRenderer()
  const keymap = Keymap.use()
  const shortcut = Keymap.useShortcut("session.background")
  const running = createMemo(() => {
    if (!shortcut()) return
    const current = props.messages.findLast(
      (message): message is SessionMessageAssistant => message.type === "assistant" && !message.time.completed,
    )
    const part = current?.content.find((part): part is SessionMessageAssistantTool => {
      if (part.type !== "tool" || part.state.status !== "running") return false
      const name = canonicalToolName(part.name)
      // Only a script running as a job can move to the background.
      return name === "shell" || (name === "execute" && part.state.metadata.background === true)
    })
    if (!current || !part) return
    return { key: `${current.id}:${part.id}`, started: part.time.ran ?? part.time.created }
  })
  const visible = createDelayedPresence(
    running,
    (tool) => Math.max(0, BACKGROUND_TOOL_HINT_DELAY - (Date.now() - tool.started)),
    (previous, next) => previous.key === next.key && previous.started === next.started,
  )
  return (
    <Show when={visible() && shortcut()}>
      {(value) => (
        <box marginTop={1} paddingLeft={3} flexShrink={0}>
          <text
            alignSelf="flex-start"
            fg={theme.text.muted}
            onMouseUp={(event) => {
              if (event.button !== 0 || !plainClick(renderer, event)) return
              const anchor = renderer.getSelection()?.anchor
              if (!anchor || anchor.x !== event.x || anchor.y !== event.y) return
              event.stopPropagation()
              keymap.dispatch("session.background")
            }}
          >
            Press <span style={{ fg: theme.text.base }}>{value()}</span> to move running work to the background
          </text>
        </box>
      )}
    </Show>
  )
}

function SessionMessageView(props: { message: SessionMessageInfo }) {
  return (
    <Switch>
      <Match when={props.message.type === "user"}>
        <UserMessage message={props.message as SessionMessageUser} />
      </Match>
      <Match when={props.message.type === "shell"}>
        <ShellMessage message={props.message as Extract<SessionMessageInfo, { type: "shell" }>} />
      </Match>
      <Match
        when={
          props.message.type === "agent-switched" ||
          props.message.type === "model-switched" ||
          props.message.type === "location-switched"
        }
      >
        <SessionSwitchMessageV2 message={props.message} />
      </Match>
      <Match
        when={props.message.type === "system" || props.message.type === "synthetic" || props.message.type === "skill"}
      >
        <Show when={props.message.type === "skill"} fallback={<SessionNoticeMessageV2 message={props.message} />}>
          <SessionSkillMessage message={props.message as Extract<SessionMessageInfo, { type: "skill" }>} />
        </Show>
        <SessionMedia match={(item) => item.id === `${props.message.id}:generated`} />
      </Match>
      <Match when={props.message.type === "compaction"}>
        <CompactionMessage message={props.message as Extract<SessionMessageInfo, { type: "compaction" }>} />
      </Match>
      <Match when={props.message.type === "idle" ? props.message.error : undefined}>
        {(error) => <ExecutionError error={error()} />}
      </Match>
    </Switch>
  )
}

function ExecutionError(props: { error: NonNullable<Extract<SessionMessageInfo, { type: "idle" }>["error"]> }) {
  const theme = useTheme()
  return (
    <box paddingLeft={3}>
      <text fg={theme.text.feedback.error.base}>Error: {errorMessage(props.error)}</text>
    </box>
  )
}

function SessionPartView(props: {
  partRef: PartRef
  message: (messageID: string) => SessionMessageInfo | undefined
  images?: boolean
}) {
  const message = createMemo(() => props.message(props.partRef.messageID))
  const part = createMemo(() => {
    const item = message()
    if (item?.type !== "assistant") return
    return resolvePart(item, props.partRef.partID)
  })
  return (
    <Show when={part()}>
      {(item) => (
        <Switch>
          <Match when={item().type === "text"}>
            <TextPart
              part={item() as SessionMessageAssistantText}
              partID={props.partRef.partID}
              message={message() as SessionMessageAssistant}
              last={false}
            />
          </Match>
          <Match when={item().type === "reasoning"}>
            <ReasoningPart
              part={item() as SessionMessageAssistantReasoning}
              message={message() as SessionMessageAssistant}
              last={false}
            />
          </Match>
          <Match when={item().type === "tool"}>
            <ToolPart
              part={item() as SessionMessageAssistantTool}
              messageID={props.partRef.messageID}
              images={props.images}
            />
          </Match>
        </Switch>
      )}
    </Show>
  )
}

function AssistantFooter(props: { message: SessionMessageAssistant }) {
  const ctx = use()
  const config = useConfig()
  const data = useData()
  const local = useLocal()
  const theme = useTheme()
  const model = createMemo(
    () =>
      ctx
        .models()
        .find((model) => model.providerID === props.message.model.providerID && model.id === props.message.model.id)
        ?.name ?? `${props.message.model.providerID}/${props.message.model.id}`,
  )
  const messages = createMemo(() => data.session.message.list(ctx.sessionID))
  const turn = () => ({ index: ctx.messageIndex(props.message.id), legacy: ctx.legacyTurns() })
  const duration = createMemo(() => SessionTurn.duration(messages(), props.message, turn()))
  const tokensPerSecond = createMemo(() => SessionTurn.tokensPerSecond(messages(), props.message, turn()))
  const interrupted = createMemo(() => props.message.error?.message === "Step interrupted")
  const freeLimit = createMemo(() => props.message.error?.type === "provider.free-limit")
  const limitNotice = useLimitNotice(() => props.message)
  return (
    <>
      <Show when={props.message.error && !interrupted() && !props.message.retry}>
        <Switch
          fallback={
            <box paddingLeft={3}>
              <text fg={theme.text.feedback.error.base}>Error: {errorMessage(props.message.error)}</text>
            </box>
          }
        >
          <Match when={freeLimit()}>
            <FreeLimitNotice />
          </Match>
          <Match when={limitNotice()}>{(notice) => <UsageLimitNotice notice={notice()} />}</Match>
        </Switch>
      </Show>
      <AssistantRetry retry={props.message.retry} />
      <box paddingLeft={3} marginTop={props.message.retry || (props.message.error && !interrupted()) ? 1 : 0}>
        <text>
          <span style={{ fg: props.message.error ? theme.text.muted : local.agent.color(props.message.agent) }}>
            {Locale.titlecase(props.message.agent)}
          </span>
          <Show when={ctx.terminal.width >= 28}>
            <span style={{ fg: theme.text.muted }}> · {model()}</span>
          </Show>
          <Show when={duration() && (ctx.terminal.width < 28 || ctx.terminal.width >= 36)}>
            <span style={{ fg: theme.text.muted }}> · {Locale.duration(duration())}</span>
          </Show>
          <Show when={config.data.session.tps && tokensPerSecond()}>
            {(value) => <span style={{ fg: theme.text.muted }}> · {value().toFixed(1)} tok/s</span>}
          </Show>
          <Show when={interrupted()}>
            <span style={{ fg: theme.text.muted }}> · interrupted</span>
          </Show>
        </text>
      </box>
    </>
  )
}

function SessionSwitchMessageV2(props: { message: SessionMessageInfo }) {
  const ctx = use()
  const theme = useTheme()
  if (props.message.type === "location-switched")
    return (
      <box paddingLeft={3}>
        <text>
          <span style={{ fg: theme.text.muted }}>↳ Moved to </span>
          <span style={{ fg: theme.text.feedback.info.base }}>{props.message.location.directory}</span>
        </text>
      </box>
    )
  const text = () => {
    if (props.message.type === "agent-switched") {
      const agent = Locale.titlecase(props.message.agent)
      if (props.message.previous && props.message.previous !== props.message.agent)
        return `Switched agent from ${Locale.titlecase(props.message.previous)} to ${agent}`
      return `Switched agent to ${agent}`
    }
    if (props.message.type === "model-switched")
      return switchLabel(props.message.model, ctx.models(), props.message.previous)
    return ""
  }
  return (
    <box paddingLeft={3}>
      <text fg={theme.text.muted}>{text()}</text>
    </box>
  )
}

function SessionNoticeMessageV2(props: { message: SessionMessageInfo }) {
  const ctx = use()
  const theme = useTheme()
  const renderer = useRenderer()
  const { navigate } = useRoute()
  const [hover, setHover] = createSignal(false)
  const metadata = () => (props.message.type === "synthetic" ? props.message.metadata : undefined)
  const source = () => stringValue(metadata()?.source)
  const completion = () => source() === "subagent" || source() === "shell" || source() === "codemode"
  const childID = () => (source() === "subagent" ? stringValue(metadata()?.childID) : undefined)
  const state = () => stringValue(metadata()?.state)
  const actor = () => {
    if (source() === "shell") return "Shell"
    if (source() === "codemode") return "Script"
    return Locale.titlecase(stringValue(metadata()?.agent) ?? "Subagent")
  }
  const text = () => {
    if (props.message.type === "system") return props.message.description ?? "Instructions updated"
    if (props.message.type === "synthetic") return props.message.description ?? ""
    return ""
  }
  const description = () => {
    if (source() === "codemode") return stringValue(metadata()?.jobID) ?? ""
    return source() === "shell" ? text().replace(/\s+/g, " ").trim() : text()
  }
  const status = () => {
    if (state() === "completed") return "finished"
    if (state() === "error") return "failed"
    return state() ?? "finished"
  }
  const heading = () => `${state() === "completed" ? "↳" : "!"} ${actor()} ${status()}`
  const suffix = () => Locale.truncateWidth(` · ${description()}`, Math.max(0, ctx.width - 3 - stringWidth(heading())))
  const color = () => {
    if (state() === "error") return theme.text.feedback.error.base
    if (state() === "cancelled") return theme.text.feedback.warning.base
    if (hover() && childID()) return theme.text.base
    return theme.text.feedback.info.base
  }
  return (
    <Show
      when={completion()}
      fallback={
        <InlineToolRow icon={source() === "goal" ? "◎" : "◈"} color={theme.text.muted} pending="Notice" complete={true}>
          {text()}
        </InlineToolRow>
      }
    >
      <box
        marginLeft={3}
        onMouseOver={() => childID() && setHover(true)}
        onMouseOut={() => setHover(false)}
        onMouseUp={() => {
          if (renderer.getSelection()?.getSelectedText()) return
          const id = childID()
          if (id) navigate({ type: "session", sessionID: id })
        }}
      >
        <text wrapMode="none">
          <span style={{ fg: color() }}>{heading()}</span>
          <span style={{ fg: theme.text.muted }}>{suffix()}</span>
        </text>
      </box>
    </Show>
  )
}

function SessionSkillMessage(props: { message: Extract<SessionMessageInfo, { type: "skill" }> }) {
  const theme = useTheme()
  return (
    <InlineToolRow icon="→" color={theme.text.muted} pending="Skill" complete={true}>
      Skill {props.message.name}
    </InlineToolRow>
  )
}

/** Only a finished summary folds: a running one streams, and a failure shows its error. */
const canFold = (message: Extract<SessionMessageInfo, { type: "compaction" }>) =>
  message.status === "completed" && message.summary.trim() !== ""

function CompactionMessage(props: { message: Extract<SessionMessageInfo, { type: "compaction" }> }) {
  const ctx = use()
  const theme = useTheme()
  const renderer = useRenderer()
  const folds = useCompactionFoldExperiment()
  const [hover, setHover] = createSignal(false)
  const status = () => props.message.status
  const cancelled = () => props.message.status === "failed" && props.message.error.type === "aborted"
  const text = () =>
    props.message.status === "failed" ? (cancelled() ? "" : props.message.error.message) : props.message.summary
  const content = createMemo(() => text().trim())
  const foldable = () => folds() && canFold(props.message)
  const expanded = () => !foldable() || ctx.groupExpanded(props.message.id, "compaction")
  const matches = () => (expanded() ? 0 : ctx.find.matches?.(props.message.id))
  const color = () => (status() === "failed" && !cancelled() ? theme.text.feedback.error.base : theme.text.muted)
  const labelColor = () => (foldable() && hover() ? theme.text.base : color())
  // Usage of the compaction request itself; the resulting context size only shows on the next assistant step.
  const usage = () => {
    if (props.message.status === "running" || !props.message.tokens) return
    const tokens = props.message.tokens
    const input = tokens.input + tokens.cache.read + tokens.cache.write
    const output = tokens.output + tokens.reasoning
    if (input + output <= 0) return
    return `${Locale.number(input)} in · ${Locale.number(output)} out`
  }
  return (
    <box>
      <box
        flexDirection="row"
        alignItems="center"
        onMouseOver={() => setHover(true)}
        onMouseOut={() => setHover(false)}
        onMouseUp={(event) => {
          if (!foldable() || renderer.getSelection()?.getSelectedText()) return
          ctx.setGroupExpanded(props.message.id, !expanded(), event.currentTarget)
        }}
      >
        <box border={["top"]} borderColor={color()} flexGrow={1} />
        <box flexDirection="row" gap={1} paddingLeft={1} paddingRight={1}>
          <Switch>
            <Match when={foldable()}>
              <text fg={labelColor()}>{expanded() ? "−" : "+"}</text>
            </Match>
            <Match when={status() === "running"}>
              <Show when={ctx.config.animations ?? true} fallback={<text fg={color()}>⋯</text>}>
                <spinner frames={SPINNER_FRAMES} interval={80} color={color()} />
              </Show>
            </Match>
            <Match when={status() === "failed" && !cancelled()}>
              <text fg={color()}>✗</text>
            </Match>
          </Switch>
          <text fg={labelColor()}>
            {props.message.status === "completed" && props.message.native?.messages
              ? "Provider compaction"
              : "Compaction"}
          </text>
          <Show when={cancelled()}>
            <text fg={color()}>· cancelled</text>
          </Show>
          <Show when={usage()}>
            <text fg={labelColor()}>· {usage()}</text>
          </Show>
          <Show when={matches()}>
            <text fg={labelColor()}>
              ·{" "}
              <span style={{ bg: theme.find.background.match }}>
                {matches()} {matches() === 1 ? "match" : "matches"}
              </span>
            </text>
          </Show>
        </box>
        <box border={["top"]} borderColor={color()} flexGrow={1} />
      </box>
      {/* Find counts what markdown shows, so it needs a folded summary mounted too. */}
      <Show when={content() && (expanded() || ctx.find.pattern())}>
        <CompactionBody
          messageID={props.message.id}
          content={content()}
          streaming={status() === "running"}
          visible={expanded()}
        />
      </Show>
    </box>
  )
}

// Links, math and Find paint the markdown they mount with, so they mount again when a summary opens.
function CompactionBody(props: { messageID: string; content: string; streaming: boolean; visible: boolean }) {
  const ctx = use()
  const theme = useTheme()
  const { currentSyntax: syntax } = useThemes()
  const plugins = usePlugin()
  const links = useSessionLinks()
  const math = useInlineMath()
  const find = useFindHighlight(() => ({ messageID: props.messageID, partID: "message", text: props.content }))
  return (
    <box visible={props.visible} paddingTop={1} paddingLeft={3}>
      <markdown
        ref={(renderable) => {
          links(renderable)
          math(renderable)
          find(renderable)
        }}
        syntaxStyle={syntax()}
        renderBlock={plugins.markdown()}
        streaming={props.streaming}
        content={props.content}
        tableOptions={{ style: "grid", cellPaddingX: 1, borderColor: theme.border.base }}
        conceal={ctx.markdownMode() === "rendered"}
        fg={theme.markdown.text}
        bg={theme.background.base}
      />
    </box>
  )
}

function CompactionQueued() {
  const theme = useTheme()
  return (
    <box flexDirection="row" alignItems="center">
      <box border={["top"]} borderColor={theme.border.base} flexGrow={1} />
      <box flexDirection="row" gap={1} paddingLeft={1} paddingRight={1}>
        <text fg={theme.text.muted}>◇</text>
        <text fg={theme.text.muted}>Compaction queued</text>
      </box>
      <box border={["top"]} borderColor={theme.border.base} flexGrow={1} />
    </box>
  )
}

function RevertMessage(props: {
  count: number
  files: ReadonlyArray<{
    readonly file: string
    readonly status: "added" | "modified" | "deleted"
    readonly additions: number
    readonly deletions: number
  }>
}) {
  const ctx = use()
  const theme = useTheme()
  const client = useClient()
  const toast = useToast()
  const renderer = useRenderer()
  const [hover, setHover] = createSignal(false)
  const redoKey = Keymap.useShortcut("session.redo")
  return (
    <box
      onMouseOver={() => setHover(true)}
      onMouseOut={() => setHover(false)}
      onMouseUp={() => {
        if (renderer.getSelection()?.getSelectedText()) return
        void (async () => {
          const error = await client.api.session.revert.clear({ sessionID: ctx.sessionID }).then(
            () => undefined,
            (error) => error,
          )
          if (error) toast.show({ message: errorMessage(error), variant: "error", duration: 5000 })
          if (!error) clearRestoredSessionPrompt(ctx.sessionID, renderer.widthMethod)
        })()
      }}
      flexShrink={0}
      marginTop={1}
      border={["left"]}
      customBorderChars={SplitBorder.customBorderChars}
      borderColor={theme.background.raised.base}
    >
      <box
        paddingTop={1}
        paddingBottom={1}
        paddingLeft={2}
        paddingRight={2}
        backgroundColor={hover() ? theme.decrease(theme.background.raised.base) : theme.background.raised.base}
      >
        <text fg={theme.text.muted}>
          {props.count} message{props.count === 1 ? "" : "s"} reverted
        </text>
        <Show when={props.files.length > 0}>
          <box paddingTop={1} paddingBottom={1} flexDirection="column">
            <For each={props.files}>
              {(file) => (
                <box flexDirection="row" gap={1} flexShrink={0}>
                  <text fg={theme.text.muted}>{statusLabel(file.status)}</text>
                  <FilePath
                    value={file.file}
                    maxWidth={Math.max(
                      2,
                      ctx.width -
                        7 -
                        (file.additions > 0 ? stringWidth(`+${file.additions}`) + 1 : 0) -
                        (file.deletions > 0 ? stringWidth(`-${file.deletions}`) + 1 : 0),
                    )}
                    fg={theme.text.base}
                  />
                  <Show when={file.additions > 0}>
                    <text fg={theme.diff.text.added}>+{file.additions}</text>
                  </Show>
                  <Show when={file.deletions > 0}>
                    <text fg={theme.diff.text.removed}>-{file.deletions}</text>
                  </Show>
                </box>
              )}
            </For>
          </box>
        </Show>
        <text fg={theme.text.muted}>
          <span style={{ fg: theme.text.base }}>{redoKey()}</span> or /redo to restore
        </text>
      </box>
    </box>
  )
}

function ShellMessage(props: { message: Extract<SessionMessageInfo, { type: "shell" }> }) {
  const error = createMemo(() => {
    if (props.message.status === "killed") return "Command cancelled"
    if (props.message.status === "timeout") return "Command timed out"
    if (props.message.exit !== undefined && props.message.exit !== 0)
      return `Command exited with code ${props.message.exit}`
  })

  return (
    <ShellDisplay
      expansionKey={JSON.stringify(["shell-message", props.message.id])}
      shellID={props.message.shellID}
      command={props.message.command}
      status={props.message.status === "running" ? "running" : "completed"}
      output={props.message.output?.output}
      error={error()}
    />
  )
}

function UserMessage(props: { message: SessionMessageUser }) {
  const ctx = use()
  const newDesigns = useNewDesigns()
  const richMedia = useRichMedia()
  const data = useData()
  const local = useLocal()
  // Opted-in reads leave stored files as `media:` refs, a PromptAttachment variant the generated message type omits.
  const files = createMemo(() => deduplicateVisibleImages<PromptAttachment>(props.message.files ?? []))
  const skills = createMemo(() => props.message.skills ?? [])
  const images = createMemo(() =>
    files().flatMap((file) =>
      file.mime.startsWith("image/")
        ? [{ uri: "uri" in file ? file.uri : `data:${file.mime};base64,${file.data}` }]
        : [],
    ),
  )
  const themes = useThemes()
  const theme = useTheme()
  const mode = themes.mode
  const [hover, setHover] = createSignal(false)
  const color = createMemo(() => local.agent.color(data.session.get(ctx.sessionID)?.agent ?? "build"))
  const delivery = createMemo(() => ctx.pendingDelivery(props.message.id))
  const dialog = useDialog()
  const renderer = useRenderer()

  const updatePendingSteer = async (action: "queue" | "cancel") => {
    if (await ctx.mutatePending(action, props.message.id)) dialog.clear()
  }

  return (
    <Show when={props.message.text.trim() || files().length || skills().length}>
      <box
        border={["left"]}
        borderColor={delivery() ? theme.border.base : color()}
        customBorderChars={SplitBorder.customBorderChars}
        backgroundColor={ctx.raised?.() ? theme.decrease(theme.background.raised.base) : theme.background.raised.base}
      >
        <Show when={richMedia()} fallback={<SessionImages images={images()} paddingLeft={2} />}>
          <SessionMedia match={inPart(props.message.id, "file")} paddingLeft={2} />
        </Show>
        <box
          onMouseOver={() => {
            setHover(true)
          }}
          onMouseOut={() => {
            setHover(false)
          }}
          onMouseUp={(event) => {
            if (renderer.getSelection()?.getSelectedText()) return
            // The app opens the clicked link.
            if (clickedLink(renderer, event)) return
            if (delivery() === "steer") {
              dialog.replace(() => (
                <DialogSelect
                  title="Pending steer"
                  renderFilter={!newDesigns()}
                  options={[
                    { title: "Move to queue", value: "queue" as const },
                    { title: "Delete", value: "cancel" as const },
                  ]}
                  onSelect={(option) => {
                    void updatePendingSteer(option.value)
                  }}
                />
              ))
              return
            }
            // The dialog outlives this row, whose props go stale when a resync drops the message.
            const messageID = props.message.id
            dialog.replace(() => <DialogMessage messageID={messageID} sessionID={ctx.sessionID} />)
          }}
          paddingTop={1}
          paddingBottom={1}
          paddingLeft={2}
          paddingRight={2}
          backgroundColor={
            ctx.raised?.()
              ? hover()
                ? theme.decrease(theme.background.raised.base, 2)
                : theme.decrease(theme.background.raised.base)
              : hover()
                ? theme.decrease(theme.background.raised.base)
                : theme.background.raised.base
          }
          flexShrink={0}
        >
          <FindText
            part={{ messageID: props.message.id, partID: "message", text: props.message.text }}
            fg={theme.text.base}
          />
          <Show when={skills().length}>
            <box flexDirection="row" paddingTop={1} gap={1} flexWrap="wrap">
              <For each={skills()}>
                {(skill) => (
                  <text fg={theme.text.base}>
                    <span
                      style={{
                        bg: theme.hue.accent[mode() === "light" ? 300 : 200],
                        fg: theme.background.raised.base,
                        bold: true,
                      }}
                    >
                      {" skill "}
                    </span>
                    <span style={{ bg: theme.decrease(theme.background.raised.base), fg: theme.text.muted }}>
                      {` ${skill.name} `}
                    </span>
                  </text>
                )}
              </For>
            </box>
          </Show>
          <Show when={files().length}>
            <box flexDirection="row" paddingTop={1} gap={1} flexWrap="wrap">
              <For each={files()}>
                {(file) => {
                  const label = file.mime === "application/x-directory" ? "dir" : "file"
                  return (
                    <text fg={theme.text.base}>
                      <span
                        style={{
                          bg: theme.hue.accent[mode() === "light" ? 300 : 200],
                          fg: theme.background.raised.base,
                          bold: true,
                        }}
                      >
                        {` ${label} `}
                      </span>
                      <span style={{ bg: theme.decrease(theme.background.raised.base), fg: theme.text.muted }}>
                        {" "}
                        {file.name ?? (file.source.type === "uri" ? file.source.uri : "attachment")}{" "}
                      </span>
                    </text>
                  )
                }}
              </For>
            </box>
          </Show>
        </box>
      </box>
    </Show>
  )
}

function QueuedPromptDock(props: { prompts: { id: string; text: string }[]; onOpen: () => void }) {
  const theme = useTheme()
  const [hover, setHover] = createSignal(false)
  const next = createMemo(() => props.prompts[0]?.text.replaceAll("\n", " "))

  return (
    <box
      marginBottom={1}
      border={["left"]}
      borderColor={theme.border.base}
      customBorderChars={SplitBorder.customBorderChars}
      onMouseOver={() => setHover(true)}
      onMouseOut={() => setHover(false)}
      onMouseUp={props.onOpen}
    >
      <box
        width="100%"
        paddingTop={1}
        paddingBottom={1}
        paddingLeft={2}
        paddingRight={2}
        backgroundColor={hover() ? theme.decrease(theme.background.raised.base) : theme.background.raised.base}
        flexDirection="row"
      >
        <text fg={theme.text.muted} wrapMode="none" truncate flexGrow={1} flexShrink={1} minWidth={0}>
          <span style={{ fg: theme.text.base }}>{props.prompts.length} queued</span>
          <Show when={next()}>{(text) => <> · {text()}</>}</Show>
        </text>
      </box>
    </box>
  )
}

const FREE_LIMIT_GO_URL =
  "https://opencode.ai/go?utm_source=opencode-tui&utm_medium=app&utm_campaign=free-limit-notice"

// OpenCode Console jitters a free-tier refusal's retry-after on purpose, so it is not a reset time to show.
function FreeLimitNotice() {
  const theme = useTheme()
  return (
    <box paddingLeft={3} flexDirection="column">
      <text fg={theme.text.muted} wrapMode="word">
        You've used today's free messages.
      </text>
      <box flexDirection="row" flexWrap="wrap" columnGap={1}>
        <text fg={theme.text.muted}>Upgrade to OpenCode Go →</text>
        <Link href={FREE_LIMIT_GO_URL} fg={theme.text.base} wrapMode="none">
          opencode.ai/go
        </Link>
      </box>
      <text fg={theme.text.muted} wrapMode="word">
        Sign in → <span style={{ fg: theme.text.base }}>/connect</span> → OpenCode · Switch model →{" "}
        <span style={{ fg: theme.text.base }}>/models</span>
      </text>
    </box>
  )
}

function AssistantRetry(props: { retry: SessionMessageAssistant["retry"] }) {
  const theme = useTheme()
  const [seconds, setSeconds] = createSignal(0)
  createEffect(() => {
    const at = props.retry?.at
    if (at === undefined) return
    const update = () => setSeconds(Math.max(0, Math.ceil((at - Date.now()) / 1_000)))
    if (update() === 0) return
    const timer = setInterval(() => {
      if (update() === 0) clearInterval(timer)
    }, 1_000)
    onCleanup(() => clearInterval(timer))
  })
  return (
    <Show when={props.retry}>
      {(retry) => (
        <box paddingLeft={3}>
          <text fg={theme.text.feedback.warning.base}>
            ⚠ {seconds() > 0 ? `Retrying in ${seconds()}s` : "Retry due"} · attempt {retry().attempt} ·{" "}
            {retry().error.message}
          </text>
        </box>
      )}
    </Show>
  )
}

// Pending messages moved to individual tool pending functions

function ToolPart(props: { part: SessionMessageAssistantTool; messageID: string; images?: boolean }) {
  const ctx = use()
  const display = createMemo(() => toolDisplay(props.part.name))

  const toolprops = {
    get metadata() {
      return toolDisplayMetadata(props.part.state)
    },
    get input() {
      return typeof props.part.state.input === "string" ? {} : props.part.state.input
    },
    get output() {
      if (props.part.state.status === "streaming") return undefined
      return toolDisplayContent(props.part.state)
        .flatMap((content) => (content.type === "text" ? [content.text] : [content.name ?? content.uri]))
        .join("\n")
    },
    get tool() {
      return props.part.name
    },
    get part() {
      return props.part
    },
  }

  const content = (
    <Switch>
      <Match when={display() === "shell"}>
        <Shell {...toolprops} />
      </Match>
      <Match when={display() === "glob"}>
        <Glob {...toolprops} />
      </Match>
      <Match when={display() === "read"}>
        <Read {...toolprops} />
      </Match>
      <Match when={display() === "grep"}>
        <Grep {...toolprops} />
      </Match>
      <Match when={display() === "webfetch"}>
        <WebFetch {...toolprops} />
      </Match>
      <Match when={display() === "websearch"}>
        <WebSearch {...toolprops} />
      </Match>
      <Match when={display() === "write"}>
        <Write {...toolprops} />
      </Match>
      <Match when={display() === "edit"}>
        <Edit {...toolprops} />
      </Match>
      <Match when={display() === "subagent"}>
        <Subagent {...toolprops} />
      </Match>
      <Match when={display() === "execute"}>
        <Execute {...toolprops} />
      </Match>
      <Match when={display() === "patch"}>
        <ApplyPatch {...toolprops} />
      </Match>
      <Match when={display() === "todowrite"}>
        <TodoWrite {...toolprops} />
      </Match>
      <Match when={display() === "question"}>
        <Question {...toolprops} />
      </Match>
      <Match when={display() === "skill"}>
        <Skill {...toolprops} />
      </Match>
      <Match when={true}>
        <GenericTool {...toolprops} />
      </Match>
    </Switch>
  )
  return [
    content,
    <Show when={ctx.config.session?.tool_expansion === "always" && display() !== "generic" && display() !== "shell"}>
      <ToolDetails {...toolprops} />
    </Show>,
    <Show when={props.images !== false}>
      <ToolImages tools={[{ messageID: props.messageID, part: props.part }]} />
    </Show>,
  ]
}

function ToolImages(props: { tools: readonly ToolRef[] }) {
  const richMedia = useRichMedia()
  const images = createMemo(() => props.tools.flatMap((tool) => inlineToolImages(tool.part)))
  return (
    <Show when={richMedia()} fallback={<SessionImages images={images()} />}>
      <SessionMedia
        match={(item) => props.tools.some((tool) => inPart(tool.messageID, `tool:${tool.part.id}`)(item))}
      />
    </Show>
  )
}

function SessionImages(props: { images: readonly { uri: string }[]; paddingLeft?: number }) {
  const ctx = use()
  const dialog = useDialog()
  const images = createMemo(() => (ctx.config.session?.image_preview ? props.images : []))
  const height = createMemo(() => Math.max(4, Math.min(8, Math.floor(ctx.terminal.height / 4))))
  const visible = createMemo(() => images().slice(0, 3))

  return (
    <Show when={visible().length > 0}>
      <box
        flexDirection="row"
        flexShrink={0}
        paddingTop={1}
        paddingLeft={props.paddingLeft ?? 3}
        paddingRight={2}
        paddingBottom={1}
        gap={1}
      >
        <For each={visible()}>
          {(image, index) => {
            const media = createMediaSource(() => image.uri)
            return (
              <box
                width={height() * 2}
                height={height()}
                flexBasis={height() * 2}
                flexShrink={1}
                alignItems="center"
                justifyContent="center"
                onMouseUp={(event: MouseEvent) => {
                  if (event.button !== 0) return
                  event.stopPropagation()
                  dialog.replace(() => <DialogImagePreview images={images()} initial={index()} />)
                }}
              >
                <Show when={!media.failed()} fallback={<text>No preview</text>}>
                  <image
                    source={media.source()}
                    fit="cover"
                    protocol="auto"
                    width="100%"
                    height="100%"
                    onError={media.onError}
                  />
                </Show>
              </box>
            )
          }}
        </For>
        <Show when={images().length > visible().length}>
          <box width={8} height={height()} flexShrink={1} alignItems="center" justifyContent="center">
            <text wrapMode="none" truncate>
              +{images().length - visible().length} more
            </text>
          </box>
        </Show>
      </box>
    </Show>
  )
}

function inlineToolImages(part: SessionMessageAssistantTool) {
  return toolDisplayContent(part.state).flatMap((content) =>
    content.type === "file" &&
    content.mime.startsWith("image/") &&
    // An emptied `data:` URI is a payload the store dropped while previews were off.
    ((content.uri.startsWith("data:image/") && !content.uri.endsWith(",")) || mediaHashFromUri(content.uri))
      ? [{ uri: content.uri }]
      : [],
  )
}

type ToolProps = {
  input: Record<string, unknown>
  metadata: Record<string, unknown>
  tool: string
  output?: string
  part: SessionMessageAssistantTool
}

// The default follows config until a user explicitly toggles this row. Store only overrides,
// outside the windowed transcript, just like group disclosure.
function useToolExpansion(key: () => string) {
  const ctx = use()
  const tabs = useSessionTabs()
  const expanded = () =>
    defaultToolExpansion(tabs.toolExpanded(ctx.sessionID, key()), ctx.config.session?.tool_expansion)
  const toggle = () => tabs.setToolExpanded(ctx.sessionID, key(), !expanded())
  return [expanded, toggle] as const
}

function toolDetailsKey(part: SessionMessageAssistantTool) {
  return JSON.stringify(["tool", part.id])
}

// Keep specialized actions (diffs, permissions, subagent links and the execute dialog).
// Their normal renderer stays in place; only the opt-in raw details get a disclosure.
function ToolDetails(props: ToolProps) {
  const theme = useTheme()
  const renderer = useRenderer()
  const [expanded, toggle] = useToolExpansion(() => toolDetailsKey(props.part))
  const input = createMemo(() => Object.entries(props.input))
  const output = createMemo(() => stripAnsi(props.output?.trim() ?? ""))
  const hasOutput = createMemo(
    () => output().length > 0 || (props.part.state.status === "completed" && props.output !== undefined),
  )
  const error = createMemo(() => (props.part.state.status === "error" ? stripAnsi(props.part.state.error.message) : ""))
  return (
    <Show when={input().length > 0 || hasOutput() || error()}>
      <box paddingLeft={3 + INLINE_TOOL_ICON_WIDTH}>
        <box
          onMouseUp={() => {
            if (!renderer.getSelection()?.getSelectedText()) toggle()
          }}
        >
          <text fg={theme.text.muted}>{expanded() ? "− Details" : "+ Details"}</text>
        </box>
        <Show when={expanded()}>
          <For each={input()}>
            {([key, value]) => (
              <text wrapMode="word" fg={theme.text.base}>
                {key}: {typeof value === "string" ? value : JSON.stringify(value, null, 2)}
              </text>
            )}
          </For>
          <Show when={hasOutput()}>
            <text wrapMode="word" fg={theme.text.base}>
              output: {output() || "(empty output)"}
            </text>
          </Show>
          <Show when={error()}>
            <text wrapMode="word" fg={theme.text.feedback.error.base}>
              error: {error()}
            </text>
          </Show>
        </Show>
      </box>
    </Show>
  )
}

function GenericTool(props: ToolProps) {
  const theme = useTheme()
  const ctx = use()
  const output = createMemo(() => stripAnsi(props.output?.trim() ?? ""))
  const input = createMemo(() => Object.entries(props.input))
  const [expanded, toggle] = useToolExpansion(() => toolDetailsKey(props.part))
  const always = () => ctx.config.session?.tool_expansion === "always"
  const hasOutput = createMemo(() =>
    output().length > 0 || (always() && props.part.state.status === "completed" && props.output !== undefined),
  )
  const error = createMemo(() =>
    always() && props.part.state.status === "error" ? stripAnsi(props.part.state.error.message) : "",
  )
  const expandable = createMemo(() => input().length > 0 || hasOutput() || Boolean(error()))
  const loading = createMemo(() => props.part.state.status === "streaming" || props.part.state.status === "running")

  return (
    <>
      <InlineTool
        icon={props.part.state.status === "error" ? "✗" : "✓"}
        complete={props.part.state.status === "completed"}
        pending={props.tool}
        spinner={loading()}
        part={props.part}
        onClick={expandable() ? toggle : undefined}
        onErrorClick={always() ? toggle : undefined}
        detailsExpanded={always() ? false : undefined}
      >
        {genericToolSummary(props.tool, props.input)}
      </InlineTool>
      <Show when={expanded()}>
        <box paddingLeft={3 + INLINE_TOOL_ICON_WIDTH}>
          <For each={input()}>
            {([key, value]) => (
              <box flexDirection="row">
                <text flexShrink={0} fg={theme.text.muted}>
                  {key}:{" "}
                </text>
                <text flexGrow={1} wrapMode="word" fg={theme.text.base}>
                  {typeof value === "string" ? value : JSON.stringify(value, null, 2)}
                </text>
              </box>
            )}
          </For>
          <Show when={hasOutput() ? output() || "(empty output)" : undefined}>
            {(value) => (
              <box flexDirection="row">
                <text flexShrink={0} fg={theme.text.muted}>
                  output:{" "}
                </text>
                <text flexGrow={1} fg={theme.text.base} wrapMode="word">
                  {value()}
                </text>
              </box>
            )}
          </Show>
          <Show when={error()}>
            <text wrapMode="word" fg={theme.text.feedback.error.base}>
              error: {error()}
            </text>
          </Show>
        </box>
      </Show>
    </>
  )
}

export function genericToolSummary(tool: string, input: Record<string, unknown>) {
  const args = primitiveInputSummary(input).replace(/\s+/g, " ")
  return `${tool}${args ? ` ${args}` : ""}`
}

function useToolPermission(part: () => SessionMessageAssistantTool | undefined) {
  const ctx = use()
  const data = useData()
  const local = useLocal()
  return createMemo(() => {
    const request = data.session.permission
      .list(ctx.sessionID)
      ?.find((item) => local.permission.mode !== "autoaccept" || item.metadata?.required === true)
    return request?.source?.type === "tool" && request.source.id === part()?.id
  })
}

function InlineTool(props: {
  icon: string
  color?: RGBA
  complete: unknown
  pending: string
  spinner?: boolean
  running?: boolean
  status?: JSX.Element
  children: JSX.Element
  part: SessionMessageAssistantTool
  onClick?: () => void
  onErrorClick?: () => void
  detailsExpanded?: boolean
}) {
  const theme = useTheme()
  const renderer = useRenderer()
  const [hover, setHover] = createSignal(false)
  const [errorExpanded, setErrorExpanded] = createSignal(false)
  const permission = useToolPermission(() => props.part)

  const error = createMemo(() =>
    !props.running && props.part.state.status === "error" ? stripAnsi(props.part.state.error.message) : undefined,
  )

  const denied = createMemo(
    () =>
      error()?.includes("QuestionRejectedError") ||
      error()?.includes("rejected permission") ||
      error()?.includes("specified a rule") ||
      error()?.includes("user dismissed"),
  )

  const failed = createMemo(() => Boolean(error() && !denied()))
  const clickable = createMemo(() => Boolean(props.onClick || failed()))
  const fg = createMemo(() => {
    if (props.color) return props.color
    if (permission()) return theme.text.feedback.warning.base
    if (failed()) return theme.text.feedback.error.base
    if (hover() && props.onClick) return theme.text.base
    return theme.text.muted
  })

  return (
    <InlineToolRow
      icon={props.icon}
      color={fg()}
      errorColor={theme.text.feedback.error.base}
      failed={failed()}
      denied={Boolean(denied())}
      error={error()}
      errorExpanded={props.detailsExpanded ?? errorExpanded()}
      complete={props.complete}
      pending={props.pending}
      spinner={props.spinner}
      status={props.status}
      onMouseOver={() => clickable() && setHover(true)}
      onMouseOut={() => setHover(false)}
      onMouseUp={() => {
        if (renderer.getSelection()?.getSelectedText()) return
        if (failed()) {
          if (props.onErrorClick) return props.onErrorClick()
          setErrorExpanded((value) => !value)
          return
        }
        props.onClick?.()
      }}
    >
      {props.children}
    </InlineToolRow>
  )
}

function StatusBadge(props: { children: string; raised?: boolean }) {
  const theme = useTheme()
  const background = () => (props.raised ? theme.background.raised.base : theme.background.base)
  return (
    <text flexShrink={0} bg={theme.decrease(background())} fg={theme.text.muted}>
      {" "}
      {props.children}{" "}
    </text>
  )
}

type BlockToolProps = {
  title?: string
  path?: { label: string; value: string }
  headerColor?: RGBA
  children?: JSX.Element
  onClick?: () => void
  part?: SessionMessageAssistantTool
  spinner?: boolean
  error?: string
  errorColor?: RGBA
}

function BlockTool(props: BlockToolProps) {
  const theme = useTheme()
  const background = () => theme.background.raised.base
  const ctx = use()
  const renderer = useRenderer()
  const [hover, setHover] = createSignal(false)
  const error = createMemo(() =>
    stripAnsi(props.error ?? (props.part?.state.status === "error" ? props.part.state.error.message : "")),
  )
  const permission = useToolPermission(() => props.part)
  return (
    <box
      border={["left"]}
      flexShrink={0}
      paddingTop={1}
      paddingBottom={1}
      paddingLeft={2}
      paddingRight={2}
      gap={1}
      backgroundColor={hover() ? theme.decrease(background()) : background()}
      customBorderChars={SplitBorder.customBorderChars}
      borderColor={theme.background.base}
      onMouseOver={() => props.onClick && setHover(true)}
      onMouseOut={() => setHover(false)}
      onMouseUp={() => {
        if (renderer.getSelection()?.getSelectedText()) return
        props.onClick?.()
      }}
    >
      <Show
        when={props.path}
        fallback={
          <Show when={props.title}>
            {(title) => (
              <Show
                when={props.spinner}
                fallback={
                  <text
                    fg={permission() ? theme.text.feedback.warning.base : (props.headerColor ?? theme.text.muted)}
                  >
                    {title()}
                  </text>
                }
              >
                <Spinner color={permission() ? theme.text.feedback.warning.base : theme.text.muted}>
                  {title().replace(/^# /, "")}
                </Spinner>
              </Show>
            )}
          </Show>
        }
      >
        {(path) => (
          <box flexDirection="row" gap={1} minWidth={0}>
            <Show
              when={props.spinner}
              fallback={
                <text
                  flexShrink={0}
                  fg={permission() ? theme.text.feedback.warning.base : (props.headerColor ?? theme.text.muted)}
                >
                  {path().label}
                </text>
              }
            >
              <Spinner color={permission() ? theme.text.feedback.warning.base : theme.text.muted}>
                {path().label.replace(/^# /, "")}
              </Spinner>
            </Show>
            <FilePath
              value={path().value}
              maxWidth={Math.max(2, ctx.width - 6 - stringWidth(path().label) - (props.spinner ? 2 : 0))}
              fg={permission() ? theme.text.feedback.warning.base : (props.headerColor ?? theme.text.muted)}
            />
          </box>
        )}
      </Show>
      {props.children}
      <Show when={error()}>
        <text fg={props.errorColor ?? theme.text.feedback.error.base}>{error()}</text>
      </Show>
    </box>
  )
}

const SHELL_DISPLAY_LIMIT = 1024 * 1024

function Shell(props: ToolProps) {
  const stopped = createMemo(() => stoppedShell(props.part, props.metadata))
  return (
    <ShellDisplay
      expansionKey={toolDetailsKey(props.part)}
      part={props.part}
      input={props.input}
      shellID={stringValue(props.metadata.shellID)}
      command={stringValue(props.input.command)}
      workdir={stringValue(props.input.workdir)}
      status={props.part.state.status}
      background={props.part.state.status === "completed" && props.metadata.status === "running"}
      output={stopped()?.output ?? (stringValue(props.metadata.shellID) ? undefined : props.output)}
      error={stopped()?.notice}
    />
  )
}

// A call the user stopped fails with its output followed by a notice, which its metadata names. Its output shows like
// a finished call's and only the notice as the error. A plugin that rewrote the error gets it shown as is.
function stoppedShell(part: SessionMessageAssistantTool, metadata: Record<string, unknown>) {
  if (part.state.status !== "error" || metadata.interrupted !== true) return
  const notice = stringValue(metadata.notice)
  const message = part.state.error.message
  if (!notice || !message.endsWith(notice)) return
  return { output: message.slice(0, -notice.length).replace(/\n+$/, ""), notice }
}

function ShellDisplay(props: {
  expansionKey: string
  part?: SessionMessageAssistantTool
  input?: Record<string, unknown>
  shellID?: string
  command?: string
  workdir?: string
  status: SessionMessageAssistantTool["state"]["status"]
  background?: boolean
  output?: string
  error?: string
}) {
  const theme = useTheme()
  const ctx = use()
  const client = useClient()
  const data = useData()
  const pathFormatter = usePathFormatter()
  const renderer = useRenderer()
  // A Session can move while its shell is still running in the original Location.
  const location = data.shell.get(props.shellID ?? "")?.location ?? data.session.get(ctx.sessionID)?.location
  const permission = useToolPermission(() => props.part)
  const color = createMemo(() => (permission() ? theme.text.feedback.warning.base : theme.text.base))
  const backgroundRunning = createMemo(() => {
    const id = props.shellID
    return Boolean(id && data.shell.get(id))
  })
  const isRunning = createMemo(() => props.status === "running" || backgroundRunning())
  const workdir = createMemo(() => pathFormatter.format(props.workdir))
  const [expanded, toggle] = useToolExpansion(() => props.expansionKey)
  const always = () => ctx.config.session?.tool_expansion === "always"
  const args = createMemo(() =>
    always()
      ? Object.entries(props.input ?? {}).filter(([key]) => key !== "command" && key !== "workdir")
      : [],
  )
  const [backgroundOutput, setBackgroundOutput] = createSignal("")
  const [outputTruncated, setOutputTruncated] = createSignal(false)
  let loading = false
  let drainRequested = false
  let cursor = 0
  let wasRunning = false
  let disposed = false
  onCleanup(() => {
    disposed = true
    drainRequested = false
  })
  const loadBackgroundOutput = async (drain = false) => {
    if (disposed || (props.status === "completed" && props.output !== undefined)) return
    const id = props.shellID
    if (!id) return
    if (loading) {
      if (drain) drainRequested = true
      return
    }
    loading = true
    do {
      const response = await client.api.shell
        .output({
          id,
          cursor,
          limit: SHELL_DISPLAY_LIMIT,
          location: location ? { directory: location.directory } : undefined,
        })
        .catch(() => undefined)
      if (disposed || !response) break
      if (response.data.output)
        setBackgroundOutput((output) => {
          const next = stripAnsi(output + response.data.output)
          if (next.length <= SHELL_DISPLAY_LIMIT) return next
          setOutputTruncated(true)
          return TextBoundary.tail(next, SHELL_DISPLAY_LIMIT)
        })
      if (response.data.cursor <= cursor) break
      cursor = response.data.cursor
      if (!drain || cursor >= response.data.size) break
      const tail = Math.max(cursor, response.data.size - SHELL_DISPLAY_LIMIT)
      if (tail > cursor) {
        cursor = tail
        setOutputTruncated(true)
      }
    } while (true)
    loading = false
    if (drainRequested) {
      drainRequested = false
      void loadBackgroundOutput(true)
    }
  }
  createEffect(() => {
    const running = backgroundRunning()
    const open = expanded()
    if (!running) {
      // History may mount after the background shell has already finished. An
      // initially open row must drain it even without a prior running transition.
      if (wasRunning || open) void loadBackgroundOutput(true)
      wasRunning = false
      return
    }
    wasRunning = true
    if (props.background && !open) return
    void loadBackgroundOutput()
    const interval = renderer.clock.setInterval(() => void loadBackgroundOutput(), 1_000)
    onCleanup(() => renderer.clock.clearInterval(interval))
  })
  const output = createMemo(() => {
    if (props.status === "streaming") return ""
    if (props.shellID) {
      if (props.background && !expanded()) return ""
      if (props.status === "completed" && props.output !== undefined) return stripAnsi(props.output.trim())
      const text = stripAnsi((backgroundOutput() || props.output || "").trim())
      return outputTruncated() ? `[earlier output omitted]\n${text}` : text
    }
    return stripAnsi(props.output?.trim() ?? "")
  })
  const maxLines = 10
  const maxChars = createMemo(() => maxLines * Math.max(20, ctx.width - 8 - (isRunning() ? 2 : 0)))
  const prefix = createMemo(() => (workdir() && workdir() !== "." ? `cd ${workdir()} && ` : ""))
  const input = createMemo(() => (props.command ? `${isRunning() ? "" : "$ "}${prefix()}${props.command}` : ""))
  const collapsed = createMemo(() => collapseShellOutput(input(), output(), maxLines, maxChars()))
  const limitedInput = createMemo(() => (expanded() ? input() : collapsed().input))
  const hasOutput = createMemo(
    () => output().length > 0 || (props.status === "completed" && props.output !== undefined),
  )
  const limitedOutput = createMemo(() => {
    if (!expanded()) return always() ? "" : collapsed().output
    return output() || (always() && hasOutput() ? "(empty output)" : "")
  })
  const expandable = createMemo(
    () => Boolean(props.shellID) || collapsed().overflow || args().length > 0 || (always() && hasOutput()),
  )

  return (
    <BlockTool part={props.part} error={props.error} onClick={expandable() ? toggle : undefined}>
      <box gap={1}>
        <Show
          when={props.command}
          fallback={
            isRunning() || props.status === "streaming" ? (
              <Spinner color={color()}>Writing command…</Spinner>
            ) : (
              <text fg={theme.text.muted}>Writing command…</text>
            )
          }
        >
          <Show
            when={isRunning()}
            fallback={
              <text
                fg={theme.text.base}
                wrapMode={expanded() ? "word" : "char"}
                maxHeight={expanded() ? undefined : 2}
              >
                {limitedInput()}
              </text>
            }
          >
            <box flexDirection="row" gap={1}>
              <Spinner color={color()} />
              <text
                fg={color()}
                wrapMode={expanded() ? "word" : "char"}
                maxHeight={expanded() ? undefined : 2}
                flexGrow={1}
                minWidth={0}
              >
                {limitedInput()}
              </text>
            </box>
          </Show>
          <Show when={expanded()}>
            <For each={args()}>
              {([key, value]) => (
                <text wrapMode="word" fg={theme.text.muted}>
                  {key}: {typeof value === "string" ? value : JSON.stringify(value, null, 2)}
                </text>
              )}
            </For>
          </Show>
          <Show when={limitedOutput()}>
            <text fg={theme.text.muted}>{limitedOutput()}</text>
          </Show>
        </Show>
        <Show when={props.background}>
          <StatusBadge raised>Background</StatusBadge>
        </Show>
      </box>
    </BlockTool>
  )
}

function Write(props: ToolProps) {
  const theme = useTheme()
  const { currentSyntax: syntax } = useThemes()
  const pathFormatter = usePathFormatter()
  const code = createMemo(() => {
    return stringValue(props.input.content) ?? ""
  })

  return (
    <Switch>
      <Match when={props.part.state.status === "completed"}>
        <BlockTool
          path={{ label: "# Wrote", value: pathFormatter.format(stringValue(props.input.path)) }}
          part={props.part}
        >
          <line_number fg={theme.text.muted} minWidth={3} paddingRight={1}>
            <code
              conceal={false}
              fg={theme.text.base}
              filetype={filetype(stringValue(props.input.path))}
              syntaxStyle={syntax()}
              content={code()}
            />
          </line_number>
          <Diagnostics diagnostics={props.metadata.diagnostics} filePath={stringValue(props.input.path) ?? ""} />
        </BlockTool>
      </Match>
      <Match when={true}>
        <InlineTool icon="←" pending="Preparing write…" complete={stringValue(props.input.path)} part={props.part}>
          Write {pathFormatter.format(stringValue(props.input.path))}
        </InlineTool>
      </Match>
    </Switch>
  )
}

function Glob(props: ToolProps) {
  const pathFormatter = usePathFormatter()
  return (
    <InlineTool icon="✱" pending="Finding files…" complete={stringValue(props.input.pattern)} part={props.part}>
      Glob "{stringValue(props.input.pattern)}"{" "}
      <Show when={stringValue(props.input.path)}>in {pathFormatter.format(stringValue(props.input.path))} </Show>
      <Show when={finiteNumber(props.metadata.count)}>
        ({finiteNumber(props.metadata.count)} {finiteNumber(props.metadata.count) === 1 ? "match" : "matches"})
      </Show>
    </InlineTool>
  )
}

function Read(props: ToolProps) {
  const theme = useTheme()
  const pathFormatter = usePathFormatter()
  const isRunning = createMemo(() => props.part.state.status === "running")
  const loaded = createMemo(() => {
    if (props.part.state.status !== "completed") return []
    const value = props.metadata.loaded
    if (!value || !Array.isArray(value)) return []
    return value.filter((p): p is string => typeof p === "string")
  })
  return (
    <>
      <InlineTool
        icon="→"
        pending="Reading file…"
        complete={stringValue(props.input.path)}
        spinner={isRunning()}
        part={props.part}
      >
        Read {pathFormatter.format(stringValue(props.input.path))}
        <Show when={props.input.offset !== undefined || props.input.limit !== undefined}>
          :{finiteNumber(props.input.offset) || 1}-
          {props.input.limit ? (finiteNumber(props.input.offset) || 1) + (finiteNumber(props.input.limit) || 0) - 1 : ""}
        </Show>
      </InlineTool>
      <For each={loaded()}>
        {(filepath) => (
          <box paddingLeft={3}>
            <text fg={theme.text.muted}>
              ↳ Loaded {pathFormatter.format(filepath)}
            </text>
          </box>
        )}
      </For>
    </>
  )
}

function Grep(props: ToolProps) {
  const pathFormatter = usePathFormatter()
  return (
    <InlineTool icon="✱" pending="Searching content…" complete={stringValue(props.input.pattern)} part={props.part}>
      Grep "{stringValue(props.input.pattern)}"{" "}
      <Show when={stringValue(props.input.path)}>in {pathFormatter.format(stringValue(props.input.path))} </Show>
      <Show when={finiteNumber(props.metadata.matches)}>
        ({finiteNumber(props.metadata.matches)} {finiteNumber(props.metadata.matches) === 1 ? "match" : "matches"})
      </Show>
    </InlineTool>
  )
}

function WebFetch(props: ToolProps) {
  return (
    <InlineTool icon="%" pending="Fetching from the web…" complete={stringValue(props.input.url)} part={props.part}>
      WebFetch {stringValue(props.input.url)}
    </InlineTool>
  )
}

function WebSearch(props: ToolProps) {
  const ctx = use()
  const provider = createMemo(() => stringValue(props.metadata.provider))
  return (
    <InlineTool icon="◈" pending="Searching web…" complete={stringValue(props.input.query)} part={props.part}>
      <Show when={provider()} fallback="Web Search">
        {(value) => (
          <>
            Web Search via{" "}
            <RetryProvider
              value={{
                id: `${ctx.sessionID}:${props.part.time.created}:${props.part.id}`,
                provider: value(),
                running: props.part.state.status === "running",
              }}
              enabled={ctx.config.animations ?? true}
            />
          </>
        )}
      </Show>{" "}
      "{stringValue(props.input.query)}"
    </InlineTool>
  )
}

const subagentMoney = new Intl.NumberFormat("en-US", {
  style: "currency",
  currency: "USD",
})

function Subagent(props: ToolProps) {
  const { navigate } = useRoute()
  const data = useData()
  const sessionID = createMemo(
    () =>
      stringValue(props.metadata.sessionID) ??
      stringValue(props.metadata.sessionId) ??
      // A failed continuation may name an unrelated session, such as the parent itself.
      (props.part.state.status === "error" ? undefined : stringValue(props.input.sessionID)),
  )
  const description = createMemo(() => stringValue(props.input.description))
  const continuation = createMemo(() => Boolean(stringValue(props.input.sessionID)))
  const model = createMemo(() => subagentModelLabel(stringValue(props.input.model), data.location.model.list()))
  const isRunning = createMemo(() => {
    const id = sessionID()
    return props.part.state.status === "running" || Boolean(id && data.session.status(id) === "running")
  })

  const cost = createMemo(() => {
    const id = sessionID()
    if (!id) return 0
    return data.session.cost(id)
  })
  const costLabel = createMemo(() => (cost() > 0 ? subagentMoney.format(cost()) : undefined))

  return (
    <InlineTool
      icon={isRunning() ? "│" : continuation() ? "↳" : props.part.state.status === "completed" ? "✓" : "│"}
      spinner={isRunning()}
      running={isRunning()}
      complete={description()}
      pending="Delegating…"
      part={props.part}
      onClick={() => {
        const id = sessionID()
        if (id) navigate({ type: "session", sessionID: id })
      }}
    >
      {`${continuation() ? "Continue subagent" : `${Locale.titlecase(stringValue(props.input.agent) ?? stringValue(props.input.subagent_type) ?? "General")} Subagent`} — ${description() ?? "Subagent"}${model() ? ` · ${model()}` : ""}${costLabel() ? ` · ${costLabel()}` : ""}`}
    </InlineTool>
  )
}

export function subagentModelLabel(
  value: string | undefined,
  models: readonly Pick<ModelInfo, "providerID" | "id" | "name">[] | undefined,
) {
  if (!value) return
  const [reference, variant] = value.split("#")
  const separator = reference.indexOf("/")
  const providerID = separator === -1 ? "" : reference.slice(0, separator)
  const modelID = separator === -1 ? reference : reference.slice(separator + 1)
  const name = models?.find((item) => item.providerID === providerID && item.id === modelID)?.name
  return `${name ?? reference}${variant ? ` (${variant})` : ""}`
}

export { executeCallSummary }

export function ExecuteCallSummaryRow(props: { call: ExecuteCall; expanded?: boolean; color?: RGBA }) {
  let measured: number | undefined
  const [width, setWidth] = createSignal<number>()
  const hasUrl = () =>
    Object.values(props.call.input ?? {}).some((value) => typeof value === "string" && /^\s*https?:\/\//i.test(value))
  const summary = () => {
    if (props.expanded) return props.call.tool
    if (!hasUrl()) return executeCallSummary(props.call)
    const limit = width() ?? measured
    return limit === undefined ? executeCallSummary(props.call) : fitExecuteCallSummary(props.call, limit)
  }

  return (
    <box
      flexDirection="row"
      onSizeChange={function () {
        measured = Math.max(0, this.width - INLINE_TOOL_ICON_WIDTH)
        if (hasUrl() || width() !== undefined) setWidth(measured)
      }}
    >
      <box width={INLINE_TOOL_ICON_WIDTH} flexShrink={0}>
        <text fg={props.color}>{props.call.status === "error" ? "✗" : "›"}</text>
      </box>
      <text flexGrow={1} wrapMode="none" truncate fg={props.color}>
        {summary()}
      </text>
    </box>
  )
}

function ExecuteCallView(props: { call: Accessor<ExecuteCall>; expansionKey: string }) {
  const theme = useTheme()
  const renderer = useRenderer()
  const [expanded, toggle] = useToolExpansion(() => props.expansionKey)
  const [hover, setHover] = createSignal(false)
  const input = createMemo(() => Object.entries(props.call().input ?? {}))
  const output = createMemo(() => {
    const call = props.call()
    const text = call.output === undefined ? undefined : stripAnsi(call.output)
    return call.outputTruncated ? `${text ?? ""}${text ? "\n" : ""}[output omitted or truncated]` : text
  })
  const expandable = createMemo(() => input().length > 0 || output() !== undefined)
  const expandedColor = createMemo(() => theme.decrease(theme.text.muted))
  const color = createMemo(() => {
    if (props.call().status === "error") return theme.text.feedback.error.base
    if (hover()) return theme.text.base
    return expanded() || props.call().status === "interrupted" ? expandedColor() : theme.text.muted
  })

  return (
    <box
      paddingLeft={3}
      onMouseOver={() => expandable() && setHover(true)}
      onMouseOut={() => setHover(false)}
      onMouseUp={() => {
        if (!expandable() || renderer.getSelection()?.getSelectedText()) return
        toggle()
      }}
    >
      <ExecuteCallSummaryRow call={props.call()} expanded={expanded()} color={color()} />
      <Show when={expanded()}>
        <box paddingLeft={1} border={["left"]} borderColor={expandedColor()}>
          <For each={input()}>
            {([key, value]) => (
              <box flexDirection="row">
                <text flexShrink={0} fg={theme.text.muted}>
                  {key}:{" "}
                </text>
                <text flexGrow={1} wrapMode="word" fg={theme.text.base}>
                  {typeof value === "string" ? value : JSON.stringify(value, null, 2)}
                </text>
              </box>
            )}
          </For>
          <Show when={output() !== undefined}>
            <text
              wrapMode="word"
              fg={props.call().status === "error" ? theme.text.feedback.error.base : theme.text.base}
            >
              {props.call().status === "error" ? "error: " : "output: "}
              {output() || "(empty output)"}
            </text>
          </Show>
        </box>
      </Show>
    </box>
  )
}

// The `execute` tool streams child tool calls through metadata, not a child session like Task.
function Execute(props: ToolProps) {
  const ctx = use()
  const theme = useTheme()
  const dialog = useDialog()
  const isLoading = createMemo(() => props.part.state.status === "streaming" || props.part.state.status === "running")
  const calls = createMemo(() => executeCalls(props.metadata.toolCalls))
  // One block per change a script made, in order; a change past the size cap or to a binary file has no patch.
  const files = createMemo(() => parseScriptChanges(props.metadata.files))
  const output = createMemo(() => stripAnsi(props.output?.trim() ?? ""))
  const hasRuntimeError = createMemo(() => props.metadata.error === true || props.part.state.status === "error")
  const outputPreview = createMemo(() => collapseToolOutput(output(), 4, 4 * Math.max(20, ctx.width - 6)).output)
  const showOutput = createMemo(() => ctx.config.session?.tool_expansion !== "always" && output() && hasRuntimeError())
  const openDetails = () => {
    // The dialog outlives this row, whose props go stale when a resync drops the message.
    const part = props.part
    dialog.replace(() => <DialogExecute part={part} />)
  }

  return (
    <>
      <InlineTool
        icon={hasRuntimeError() ? "✗" : props.part.state.status === "completed" ? "✓" : "│"}
        color={hasRuntimeError() ? theme.text.feedback.error.base : undefined}
        spinner={isLoading()}
        pending="execute"
        complete={true}
        part={props.part}
        onClick={openDetails}
        onErrorClick={openDetails}
      >
        execute
      </InlineTool>
      <Index each={calls()}>
        {(call, index) => (
          <ExecuteCallView call={call} expansionKey={JSON.stringify(["execute-child", props.part.id, index])} />
        )}
      </Index>
      <Show when={showOutput()}>
        <box paddingLeft={3}>
          <For each={outputPreview().split("\n")}>
            {(line, index) => (
              <text fg={theme.text.feedback.error.base}>
                {index() === 0 ? "↳ " : "  "}
                {line}
              </text>
            )}
          </For>
        </box>
      </Show>
      <Show when={files().length > 0}>
        <box marginTop={1}>
          <PatchedFiles files={files()} />
        </box>
      </Show>
    </>
  )
}

function Edit(props: ToolProps) {
  const ctx = use()
  const theme = useTheme()
  const { currentSyntax: syntax } = useThemes()
  const pathFormatter = usePathFormatter()

  const view = createMemo(() => {
    const diffView = ctx.config.diffs?.view
    if (diffView === "unified") return "unified"
    if (diffView === "split") return "split"
    // Default to "auto" behavior
    return ctx.width > 120 ? "split" : "unified"
  })

  const file = createMemo(() => parseApplyPatchFiles(props.metadata.files)[0])
  const path = createMemo(() => file()?.relativePath ?? stringValue(props.input.path))

  return (
    <Switch>
      <Match when={file()}>
        {(item) => (
          <BlockTool path={{ label: "← Edit", value: pathFormatter.format(path()) }} part={props.part}>
            <box paddingLeft={1} paddingRight={1}>
              <PatchDiff
                diff={item().patch}
                hunkFg={theme.diff.text.hunkHeader}
                view={view()}
                filetype={filetype(path())}
                syntaxStyle={syntax()}
                showLineNumbers={true}
                width="100%"
                wrapMode={ctx.diffWrapMode()}
                fg={theme.text.base}
                addedBg={theme.diff.background.added}
                removedBg={theme.diff.background.removed}
                contextBg={theme.diff.background.context}
                addedSignColor={theme.diff.highlight.added}
                removedSignColor={theme.diff.highlight.removed}
                lineNumberFg={theme.diff.lineNumber.text}
                lineNumberBg={theme.diff.background.context}
                addedLineNumberBg={theme.diff.lineNumber.background.added}
                removedLineNumberBg={theme.diff.lineNumber.background.removed}
              />
            </box>
            <Diagnostics diagnostics={props.metadata.diagnostics} filePath={stringValue(props.input.path) ?? ""} />
          </BlockTool>
        )}
      </Match>
      <Match when={true}>
        <BlockTool
          path={
            stringValue(props.input.path)
              ? { label: "← Edit", value: pathFormatter.format(stringValue(props.input.path)) }
              : undefined
          }
          title={stringValue(props.input.path) ? undefined : "# Preparing edit…"}
          part={props.part}
          spinner={props.part.state.status === "streaming"}
        />
      </Match>
    </Switch>
  )
}

function ApplyPatch(props: ToolProps) {
  const ctx = use()
  const theme = useTheme()
  const pathFormatter = usePathFormatter()
  const files = createMemo(() => parseApplyPatchFiles(props.metadata.files))
  const targets = createMemo(() => {
    const patch = stringValue(props.input.patchText)
    if (!patch) return []
    return [...patch.matchAll(/\*\*\* (?:Add|Update|Delete) File: ([^\r\n]+)/g)].map((match) => match[1].trim())
  })
  const applied = createMemo(() => {
    const applied = props.metadata.applied
    if (!Array.isArray(applied)) return []
    return applied.flatMap((value) => {
      const item = recordValue(value)
      const type = stringValue(item?.type)
      const resource = stringValue(item?.resource)
      return type && resource ? [{ type, resource }] : []
    })
  })
  return (
    <Switch>
      <Match when={files().length > 0}>
        <PatchedFiles files={files()} part={props.part} />
      </Match>
      <Match when={applied().length > 0}>
        <box flexDirection="column" gap={1}>
          <For each={applied()}>
            {(file) => (
              <BlockTool
                path={{
                  label: file.type === "add" ? "# Created" : file.type === "delete" ? "# Deleted" : "← Patched",
                  value: pathFormatter.format(file.resource),
                }}
                part={props.part}
              >
                <FilePath
                  value={file.resource}
                  maxWidth={Math.max(2, ctx.width - 5)}
                  fg={file.type === "delete" ? theme.diff.text.removed : theme.text.muted}
                />
              </BlockTool>
            )}
          </For>
        </box>
      </Match>
      <Match when={true}>
        <BlockTool
          path={
            targets().length === 1
              ? {
                  label: props.part.state.status === "error" ? "# Patch failed" : "Patching",
                  value: pathFormatter.format(targets()[0]),
                }
              : undefined
          }
          title={
            targets().length === 1 ? undefined : props.part.state.status === "error" ? "# Patch failed" : "Patching"
          }
          part={props.part}
          spinner={props.part.state.status === "streaming" || props.part.state.status === "running"}
          headerColor={props.part.state.status === "error" ? theme.text.feedback.error.base : undefined}
          errorColor={props.part.state.status === "error" ? theme.text.muted : undefined}
        />
      </Match>
    </Switch>
  )
}

function TodoWrite(props: ToolProps) {
  const theme = useTheme()
  const todos = createMemo(() => parseTodos(props.input.todos))
  return (
    <Switch>
      <Match when={props.part.state.status === "completed" && todos().length > 0}>
        <BlockTool title="# Todos" part={props.part}>
          <box>
            <For each={todos()}>{(todo) => <TodoItem theme={theme} todo={todo} />}</For>
          </box>
        </BlockTool>
      </Match>
      <Match when={true}>
        <InlineTool
          icon="⚙"
          pending="Updating todos…"
          complete={props.part.state.status === "completed" || props.part.state.status === "error"}
          part={props.part}
        >
          {props.part.state.status === "error" ? "Todo update failed" : "Cleared todos"}
        </InlineTool>
      </Match>
    </Switch>
  )
}

function Question(props: ToolProps) {
  const theme = useTheme()
  const questions = createMemo(() => parseQuestions(props.input.questions))
  const answers = createMemo(() => parseQuestionAnswers(props.metadata.answers))
  const count = createMemo(() => questions().length)

  function format(answer?: ReadonlyArray<string>) {
    if (!answer?.length) return "(no answer)"
    return answer.join(", ")
  }

  return (
    <Switch>
      <Match when={answers()}>
        <BlockTool title="# Questions" part={props.part}>
          <box gap={1}>
            <For each={questions()}>
              {(q, i) => (
                <box flexDirection="column">
                  <text fg={theme.text.muted}>{q.question}</text>
                  <text fg={theme.text.base}>{format(answers()?.[i()])}</text>
                </box>
              )}
            </For>
          </box>
        </BlockTool>
      </Match>
      <Match when={true}>
        <InlineTool icon="→" pending="Asking questions…" complete={count()} part={props.part}>
          Asked {count()} question{count() !== 1 ? "s" : ""}
        </InlineTool>
      </Match>
    </Switch>
  )
}

function Skill(props: ToolProps) {
  const name = createMemo(() => stringValue(props.metadata.name) ?? stringValue(props.input.id))
  return (
    <InlineTool icon="→" pending="Loading skill…" complete={name()} part={props.part}>
      Skill "{name()}"
    </InlineTool>
  )
}

function Diagnostics(props: { diagnostics: unknown; filePath: string }) {
  const theme = useTheme()
  const terminalEnvironment = useTuiTerminalEnvironment()
  const errors = createMemo(() => {
    const normalized = normalizePath(
      typeof props.filePath === "string" ? props.filePath : "",
      terminalEnvironment.platform,
    )
    return parseDiagnostics(props.diagnostics, normalized)
  })

  return (
    <Show when={errors().length}>
      <box>
        <For each={errors()}>
          {(diagnostic) => (
            <text fg={theme.text.feedback.error.base}>
              Error [{diagnostic.range.start.line + 1}:{diagnostic.range.start.character + 1}] {diagnostic.message}
            </text>
          )}
        </For>
      </box>
    </Show>
  )
}

function stringValue(value: unknown) {
  return typeof value === "string" ? value : undefined
}

function recordValue(value: unknown): Record<string, unknown> | undefined {
  return isRecord(value) ? value : undefined
}

function formatSessionTranscript(
  session: SessionInfo,
  messages: SessionMessageInfo[],
  thinking: boolean,
  tools = true,
) {
  const body = messages.flatMap((message) => {
    if (message.type === "user") return [`## User\n\n${message.text}`]
    if (message.type === "shell")
      return [`## Shell\n\n\`\`\`\n$ ${message.command}\n${message.output?.output ?? ""}\n\`\`\``]
    if (message.type !== "assistant") return []
    const content = message.content.flatMap((item) => {
      if (item.type === "text") return [item.text]
      if (item.type === "reasoning") return thinking ? [`_Thinking:_\n\n${item.text}`] : []
      if (!tools) return []
      const input = typeof item.state.input === "string" ? item.state.input : JSON.stringify(item.state.input, null, 2)
      const output =
        item.state.status === "error"
          ? item.state.error.message
          : item.state.status === "streaming"
            ? ""
            : toolDisplayContent(item.state)
                .flatMap((entry) => (entry.type === "text" ? [entry.text] : [entry.name ?? entry.uri]))
                .join("\n")
      return [`**Tool: ${item.name}**\n\n**Input:**\n\`\`\`json\n${input}\n\`\`\`\n\n${output}`]
    })
    if (content.length === 0) return []
    return [`## Assistant\n\n${content.join("\n\n")}`]
  })
  return `# ${withTimestampedFallback(session)}\n\n**Session ID:** ${session.id}\n**Created:** ${new Date(session.time.created).toLocaleString()}\n**Updated:** ${new Date(session.time.updated).toLocaleString()}\n\n---\n\n${body.join("\n\n---\n\n")}\n`
}

// Files a patch, or a Code Mode script, changed: one block per change with its diff, or its counts when the diff is
// missing (a deleted file, or a script's change past the size cap). A change without counts shows only its path.
// Blocks are kept by position, so a running script's stay put as its changes arrive.
// A script's error and permission request stay on its own row, so its changes take no part.
function PatchedFiles(props: { files: ReturnType<typeof parseScriptChanges>; part?: ToolProps["part"] }) {
  const ctx = use()
  const theme = useTheme()
  const { currentSyntax: syntax } = useThemes()
  const pathFormatter = usePathFormatter()
  const view = createMemo(() => {
    if (ctx.config.diffs?.view === "unified") return "unified"
    if (ctx.config.diffs?.view === "split") return "split"
    return ctx.width > 120 ? "split" : "unified"
  })

  return (
    <box flexDirection="column" gap={1}>
      <Index each={props.files}>
        {(file) => (
          <BlockTool
            path={{
              label: file().type === "add" ? "# Created" : file().type === "delete" ? "# Deleted" : "← Patched",
              value: pathFormatter.format(file().relativePath),
            }}
            part={props.part}
          >
            <Show
              when={file().type !== "delete" && file().patch.includes("@@")}
              fallback={
                <Show when={changeCounts(file())}>
                  {(counts) => (
                    <text>
                      <Show when={counts().additions}>
                        {(text) => <span style={{ fg: theme.diff.text.added }}>{text()}</span>}
                      </Show>
                      <Show when={counts().additions && counts().deletions}> </Show>
                      <Show when={counts().deletions}>
                        {(text) => <span style={{ fg: theme.diff.text.removed }}>{text()}</span>}
                      </Show>
                      {counts().unit}
                    </text>
                  )}
                </Show>
              }
            >
              <box paddingLeft={1} paddingRight={1}>
                <PatchDiff
                  diff={file().patch}
                  hunkFg={theme.diff.text.hunkHeader}
                  view={view()}
                  filetype={filetype(file().relativePath)}
                  syntaxStyle={syntax()}
                  showLineNumbers={true}
                  width="100%"
                  wrapMode={ctx.diffWrapMode()}
                  fg={theme.text.base}
                  addedBg={theme.diff.background.added}
                  removedBg={theme.diff.background.removed}
                  contextBg={theme.diff.background.context}
                  addedSignColor={theme.diff.highlight.added}
                  removedSignColor={theme.diff.highlight.removed}
                  lineNumberFg={theme.diff.lineNumber.text}
                  lineNumberBg={theme.diff.background.context}
                  addedLineNumberBg={theme.diff.lineNumber.background.added}
                  removedLineNumberBg={theme.diff.lineNumber.background.removed}
                />
              </box>
            </Show>
          </BlockTool>
        )}
      </Index>
    </box>
  )
}

/**
 * The line counts a change shows without its diff: "+2 lines", "-40 lines", "+5 -1 lines". Nothing where they are
 * unknown or zero, so a change without counts shows only its path.
 */
export function changeCounts(file: { additions?: number; deletions?: number }) {
  const additions = file.additions ?? 0
  const deletions = file.deletions ?? 0
  if (additions === 0 && deletions === 0) return undefined
  return {
    additions: additions > 0 ? `+${additions}` : "",
    deletions: deletions > 0 ? `-${deletions}` : "",
    unit: additions + deletions === 1 ? " line" : " lines",
  }
}

// A script's changes, like a patch's files, but a change may have no patch and, where nothing could be derived
// without reading the file, no counts.
export function parseScriptChanges(value: unknown) {
  if (!Array.isArray(value)) return []
  return value.flatMap((item) => {
    const file = recordValue(item)
    const status = stringValue(file?.status)
    const type =
      status === "added" ? "add" : status === "deleted" ? "delete" : status === "modified" ? "update" : undefined
    const relativePath = stringValue(file?.file)
    if (!file || !type || !relativePath) return []
    return [
      {
        type,
        relativePath,
        filePath: relativePath,
        patch: stringValue(file.patch) ?? "",
        additions: finiteNumber(file.additions),
        deletions: finiteNumber(file.deletions),
        movePath: undefined as string | undefined,
      },
    ]
  })
}

export function parseApplyPatchFiles(value: unknown) {
  if (!Array.isArray(value)) return []
  return value.flatMap((item) => {
    const file = recordValue(item)
    if (!file) return []
    const status = stringValue(file.status)
    const type =
      stringValue(file.type) ??
      (status === "added" ? "add" : status === "deleted" ? "delete" : status === "modified" ? "update" : undefined)
    const relativePath = stringValue(file.file) ?? stringValue(file.relativePath)
    const filePath = stringValue(file.filePath) ?? relativePath
    const patch = stringValue(file.patch)
    const additions = finiteNumber(file.additions)
    const deletions = finiteNumber(file.deletions)
    if (
      !type ||
      !relativePath ||
      !filePath ||
      patch === undefined ||
      additions === undefined ||
      deletions === undefined
    )
      return []
    return [{ type, relativePath, filePath, patch, additions, deletions, movePath: stringValue(file.movePath) }]
  })
}

export function parseQuestions(value: unknown) {
  if (!Array.isArray(value)) return []
  return value.flatMap((item) => {
    const question = stringValue(recordValue(item)?.question)
    return question ? [{ question }] : []
  })
}

export function parseQuestionAnswers(value: unknown) {
  if (!Array.isArray(value)) return
  return value.map((answer) =>
    Array.isArray(answer) ? answer.filter((item): item is string => typeof item === "string") : [],
  )
}

export function parseDiagnostics(value: unknown, filePath: string) {
  const diagnostics = recordValue(value)?.[filePath]
  if (!Array.isArray(diagnostics)) return []
  return diagnostics
    .flatMap((item) => {
      const diagnostic = recordValue(item)
      const start = recordValue(recordValue(diagnostic?.range)?.start)
      const line = finiteNumber(start?.line)
      const character = finiteNumber(start?.character)
      const message = stringValue(diagnostic?.message)
      if (diagnostic?.severity !== 1 || line === undefined || character === undefined || !message) return []
      return [{ range: { start: { line, character } }, message }]
    })
    .slice(0, 3)
}
