import {
  CliRenderEvents,
  RGBA,
  MouseEvent,
  type BoxRenderable,
  type Renderable,
  type ScrollBoxRenderable,
} from "@opentui/core"
import { useRenderer } from "@opentui/solid"
import { useTerminalDimensions } from "../util/terminal-dimensions"
import { batch, createEffect, createMemo, createResource, createSignal, on, onCleanup, Show } from "solid-js"
import { useConfig, useSplitViewExperiment } from "../config"
import { useData } from "../context/data"
import { Keymap } from "../context/keymap"
import { InteractivityProvider } from "../context/interactivity"
import { useLocation } from "../context/location"
import { useSessionTerminals } from "../context/session-terminals"
import { usePromptRef } from "../context/prompt"
import { usePanel } from "../context/panel"
import { useStorage } from "../context/storage"
import { useDialog } from "../ui/dialog"
import { Session } from "../routes/session"
import { Sidebar } from "../routes/session/sidebar"
import { FolderView } from "../routes/session/folder-view"
import { clampSessionPaneWidth, clampFolderPaneWidth, FOLDER_PANE_DEFAULT_WIDTH, SESSION_SIDEBAR_WIDTH } from "../ui/layout"
import { createPaneResize } from "../ui/pane-resize"
import { PaneResizeHandle } from "../ui/pane-resize-handle"
import { useToast } from "../ui/toast"
import { TerminalPane } from "./terminal-pane"
import { PanelHost } from "./panel-host"
import { useMedia } from "../context/media"

export function SessionFrame(props: { sessionID: string; verticalTabsWidth: number }) {
  const sessions = useSessionTerminals()
  const prompt = usePromptRef()
  const config = useConfig()
  const data = useData()
  const toast = useToast()
  const terminalError = () => toast.show({ variant: "error", message: "Unable to load terminal" })
  const renderer = useRenderer()
  const dimensions = useTerminalDimensions()
  const panels = usePanel()
  const dialog = useDialog()
  const media = useMedia()
  const splitView = useSplitViewExperiment()
  const location = useLocation()
  const availableWidth = () => Math.max(0, dimensions().width - props.verticalTabsWidth)
  const defaultPaneWidth = () => Math.max(1, Math.floor(panels.width() / 2))
  const [layout, updateLayout] = useStorage().store<{
    paneWidth?: number
    terminalWidth?: number
    folderWidth?: number
  }>("layout", {
    initial: {},
  })
  const paneResize = createPaneResize({
    value: () => layout.paneWidth ?? layout.terminalWidth ?? defaultPaneWidth(),
    defaultValue: defaultPaneWidth,
    clamp: (width) => clampSessionPaneWidth(width, panels.width()),
    fromMouse: (event) => dimensions().width - event.x - 1,
    contains: (event, width) => event.x >= dimensions().width - width - 1 && event.x <= dimensions().width - width,
    onCommit: (width) => {
      void updateLayout((draft) => {
        draft.paneWidth = width
      }).catch((error) => console.error("Failed to persist TUI layout", error))
    },
  })
  const folderResize = createPaneResize({
    value: () => layout.folderWidth ?? FOLDER_PANE_DEFAULT_WIDTH,
    defaultValue: () => FOLDER_PANE_DEFAULT_WIDTH,
    clamp: (width) => clampFolderPaneWidth(width, availableWidth()),
    fromMouse: (event) => dimensions().width - event.x - 1,
    contains: (event, width) => event.x >= dimensions().width - width - 1 && event.x <= dimensions().width - width,
    onCommit: (width) => {
      void updateLayout((draft) => {
        draft.folderWidth = width
      }).catch((error) => console.error("Failed to persist TUI layout", error))
    },
  })
  let resizeRelease = false
  const finishPaneResize = (event: MouseEvent) => {
    if (paneResize.resizing()) {
      // A captured drag-end can be followed by mouse-up on the focus overlay.
      resizeRelease = true
      queueMicrotask(() => {
        resizeRelease = false
      })
    }
    paneResize.onMouseUp(event)
    folderResize.onMouseUp(event)
  }
  const [folderOpen, setFolderOpen] = createSignal(false)
  const folderDirectory = createMemo(() => {
    const sessionLocation = data.session.get(props.sessionID)?.location
    return sessionLocation?.directory ?? location.current?.directory ?? data.location.default().directory
  })
  const [sidebarOpen, setSidebarOpen] = createSignal(false)
  const [sessionWidth, setSessionWidth] = createSignal<number>()
  const [activePane, setActivePane] = createSignal<"session" | "right">("session")
  const [restoreTerminalFocus, setRestoreTerminalFocus] = createSignal(false)
  let focusTerminal: (() => void) | undefined
  let focusFolder: (() => void) | undefined
  let showTerminals: (() => void) | undefined
  let sessionScroll: ScrollBoxRenderable | undefined
  let sessionNode: BoxRenderable | undefined
  let rightNode: BoxRenderable | undefined
  let panelNode: BoxRenderable | undefined
  createResource(
    () => (sessions.available() ? props.sessionID : undefined),
    (sessionID) => sessions.refresh(sessionID).catch(() => undefined),
  )
  const session = () => sessions.get(props.sessionID)
  const selectedTerminal = () => {
    if (!sessions.available()) return
    const value = session()
    return value.terminals.find((terminal) => terminal.id === value.selectedTerminalID)
  }
  const activePanel = createMemo(() => {
    const current = panels.current()
    if (current?.sessionID === props.sessionID) return current
  })
  const fullscreen = () => activePanel() !== undefined && panels.presentation() === "fullscreen"
  createEffect(
    on([activePanel, () => selectedTerminal()?.id], ([panel, terminal], previous) => {
      if (panel && panel !== previous?.[0]) {
        setSidebarOpen(false)
        if (terminal) void sessions.selectTerminal(props.sessionID, null).catch(toast.error)
        return
      }
      if (terminal && terminal !== previous?.[1]) {
        setSidebarOpen(false)
        if (panel) panels.close()
      }
    }),
  )
  const wide = createMemo(() => dimensions().width - props.verticalTabsWidth > 120)
  const sidebarVisible = createMemo(() => {
    if (data.session.get(props.sessionID)?.parentID) return false
    if (sidebarOpen()) return true
    return (config.data.session?.sidebar ?? "auto") === "auto" && wide()
  })
  const rightPane = createMemo(() => {
    if (activePanel()) return "panel"
    if (folderOpen() && splitView()) return "folder"
    if (sidebarOpen() && sidebarVisible()) return "sidebar"
    if (selectedTerminal()) return "terminal"
    if (sidebarVisible()) return "sidebar"
  })
  const toggleSidebar = () => {
    batch(() => {
      const visible = rightPane() === "sidebar"
      // On a narrow terminal the sidebar is a temporary overlay, so toggling it leaves the saved preference alone.
      if (wide())
        void config
          .update((draft) => {
            draft.session = { ...draft.session, sidebar: visible ? "hide" : "auto" }
          })
          .catch(toast.error)
      setSidebarOpen(!visible)
      if (!visible) setFolderOpen(false)
      if (!visible && activePanel()) panels.close()
      if (!visible && selectedTerminal()) void sessions.selectTerminal(props.sessionID, null).catch(toast.error)
    })
  }
  const toggleFolder = () => {
    batch(() => {
      const visible = rightPane() === "folder"
      if (visible && activePane() === "right") focusSession()
      setFolderOpen(!visible)
      if (visible) return
      setSidebarOpen(false)
      if (activePanel()) panels.close()
      if (selectedTerminal()) void sessions.selectTerminal(props.sessionID, null).catch(toast.error)
    })
  }
  const focusSession = () => {
    if (fullscreen()) return
    // Permission prompts replace the input, so returning focus must not depend on it.
    if (activePane() === "right") renderer.currentFocusedRenderable?.blur()
    setActivePane("session")
    prompt.current?.focus()
  }
  const focusRightPane = () => {
    setActivePane("right")
    if (activePanel()) {
      // Panels with their own input (such as /btw) focus it once interactive; don't steal focus back to the container.
      if (!within(renderer.currentFocusedRenderable, panelNode)) panelNode?.focus()
      return
    }
    if (rightPane() === "folder") {
      focusFolder?.()
      return
    }
    focusTerminal?.()
  }
  const onFocused = () => {
    const current = renderer.currentFocusedRenderable
    if (rightPane() !== "sidebar" && within(current, rightNode)) setActivePane("right")
    if (!fullscreen() && within(current, sessionNode)) setActivePane("session")
  }
  renderer.on(CliRenderEvents.FOCUSED_RENDERABLE, onFocused)
  onCleanup(() => renderer.off(CliRenderEvents.FOCUSED_RENDERABLE, onFocused))
  createEffect(() => {
    if (fullscreen()) focusRightPane()
  })
  createEffect(() => {
    if (rightPane() !== "terminal" && rightPane() !== "panel") setActivePane("session")
  })
  createEffect(() => {
    if (!restoreTerminalFocus() || selectedTerminal()) return
    setRestoreTerminalFocus(false)
    focusSession()
  })
  Keymap.createLayer(() => ({
    mode: "global",
    enabled: () =>
      (rightPane() === "terminal" || rightPane() === "folder" || activePanel() !== undefined) &&
      dialog.stack.length === 0 &&
      !media.viewer(),
    commands: [
      {
        id: "pane.focus.left",
        title: "Focus session pane",
        enabled: () => !fullscreen(),
        run: focusSession,
      },
      {
        id: "pane.focus.right",
        title: "Focus right pane",
        run: focusRightPane,
      },
    ],
  }))

  // Pane management stays reachable from either input scope.
  Keymap.createLayer(() => ({
    mode: "global",
    commands: [
      {
        id: "session.sidebar.toggle",
        title: rightPane() === "sidebar" ? "Hide sidebar" : "Show sidebar",
        group: "Session",
        palette: true,
        bind: false,
        run: () => {
          toggleSidebar()
          dialog.clear()
        },
      },
      {
        id: "session.toggle.split",
        title: rightPane() === "folder" ? "Hide split view" : "Show split view",
        group: "Session",
        palette: true,
        bind: false,
        enabled: () => splitView(),
        slash: { name: "split" },
        run: () => {
          toggleFolder()
          dialog.clear()
        },
      },
      ...(sessions.available()
        ? [
            {
              id: "terminal.toggle",
              title: rightPane() === "terminal" ? "Hide terminal pane" : "Show terminal pane",
              group: "Session",
              palette: true as const,
              bind: false as const,
              run: () => {
                dialog.clear()
                if (rightPane() === "terminal") {
                  focusSession()
                  void sessions.selectTerminal(props.sessionID, null).catch(toast.error)
                  return
                }
                void sessions
                  .refresh(props.sessionID)
                  .then(async () => {
                    const terminal = sessions.get(props.sessionID).terminals.at(-1)
                    if (terminal) return sessions.selectTerminal(props.sessionID, terminal.id)
                    await sessions.newTerminal(props.sessionID)
                  })
                  .catch(terminalError)
              },
            },
            {
              id: "terminal.select",
              title: "Select terminal",
              group: "Session",
              palette: true as const,
              bind: false as const,
              run: () => {
                dialog.clear()
                if (fullscreen()) panels.close()
                focusSession()
                showTerminals?.()
                void sessions.refresh(props.sessionID).catch(terminalError)
              },
            },
            {
              id: "terminal.close",
              title: "Close terminal pane",
              group: "Session",
              palette: true as const,
              bind: false as const,
              enabled: rightPane() === "terminal",
              run: () => {
                dialog.clear()
                focusSession()
                void sessions.selectTerminal(props.sessionID, null).catch(toast.error)
              },
            },
            {
              id: "session.terminal",
              title: "New terminal",
              group: "Session",
              palette: true as const,
              bind: false as const,
              slash: { name: "terminal" },
              run: async () => {
                dialog.clear()
                await sessions.newTerminal(props.sessionID).catch(terminalError)
              },
            },
          ]
        : []),
    ],
  }))

  // The keys stay off while the media viewer covers the panes they would change.
  Keymap.createLayer(() => ({
    mode: "global",
    enabled: () => !media.viewer(),
    bindings: [
      "session.sidebar.toggle",
      "session.toggle.split",
      ...(sessions.available() ? ["terminal.toggle", "terminal.select", "terminal.close", "session.terminal"] : []),
    ],
  }))

  return (
    <box
      flexGrow={1}
      minWidth={0}
      minHeight={0}
      flexDirection="row"
      position="relative"
      onMouseDrag={(event) => {
        paneResize.onMouseDrag(event)
        folderResize.onMouseDrag(event)
      }}
      onMouseDragEnd={finishPaneResize}
      onMouseUp={finishPaneResize}
    >
      <box
        id="session-pane"
        ref={(value: BoxRenderable) => (sessionNode = value)}
        flexGrow={1}
        flexBasis={0}
        minWidth={0}
        minHeight={0}
        position={fullscreen() ? "absolute" : "relative"}
        visible={!fullscreen()}
        width={fullscreen() ? Math.max(0, panels.width() - paneResize.size()) : undefined}
        height="100%"
        onSizeChange={function () {
          setSessionWidth(this.width)
        }}
      >
        <InteractivityProvider enabled={activePane() === "session" && !fullscreen()}>
          <Session
            scrollRef={(value) => (sessionScroll = value)}
            verticalTabsWidth={props.verticalTabsWidth}
            promptMuted={activePane() !== "session"}
            sidebarVisible={rightPane() === "sidebar"}
            onToggleSidebar={toggleSidebar}
            terminals={sessions.available()}
            visibleTerminalID={rightPane() === "terminal" ? selectedTerminal()?.id : undefined}
            onTerminalPicker={(show) => (showTerminals = show)}
            width={sessionWidth()}
          />
        </InteractivityProvider>
        <Show when={activePane() === "right"}>
          <box
            position="absolute"
            left={0}
            top={0}
            width="100%"
            height="100%"
            zIndex={1}
            onMouseScroll={(event) => {
              if (!sessionScroll || sessionScroll.isDestroyed) return
              const viewport = sessionScroll.viewport
              if (event.x < viewport.x || event.x >= viewport.x + viewport.width) return
              if (event.y < viewport.y || event.y >= viewport.y + viewport.height) return
              // Keep the focus-only click guard, but let the transcript handle its own wheel events.
              event.stopPropagation()
              sessionScroll.processMouseEvent(new MouseEvent(sessionScroll, event))
            }}
            // Consume the release before revealing permission buttons underneath.
            onMouseUp={() => {
              if (paneResize.resizing() || resizeRelease) return
              focusSession()
            }}
          />
        </Show>
      </box>
      <Show
        when={
          rightPane() === "terminal" ||
          rightPane() === "panel" ||
          rightPane() === "folder" ||
          (rightPane() === "sidebar" && wide())
        }
      >
        <box
          ref={(value: BoxRenderable) => (rightNode = value)}
          flexShrink={0}
          width={
            fullscreen()
              ? availableWidth()
              : rightPane() === "folder"
                ? folderResize.size()
                : rightPane() === "sidebar"
                  ? SESSION_SIDEBAR_WIDTH
                  : paneResize.size()
          }
          minWidth={0}
          minHeight={0}
        >
          <Show when={rightPane() === "folder"}>
            <FolderView
              directory={folderDirectory()}
              width={folderResize.size()}
              focused={activePane() === "right"}
              onFocus={focusRightPane}
              onFocusRequest={(focus) => (focusFolder = focus)}
            />
          </Show>
          <Show when={rightPane() === "sidebar"}>
            <Sidebar sessionID={props.sessionID} />
          </Show>
          <Show when={rightPane() === "terminal" || rightPane() === "panel"}>
            <Show
              keyed
              when={activePanel()}
              fallback={
                <Show keyed when={selectedTerminal()?.id}>
                  {(ptyID) => (
                    <TerminalPane
                      ptyID={ptyID}
                      resizing={paneResize.resizing()}
                      autoFocus={restoreTerminalFocus() || sessions.shouldFocus(ptyID)}
                      onAutoFocus={() => {
                        sessions.clearFocus(ptyID)
                        setRestoreTerminalFocus(false)
                      }}
                      onFocusRequest={(value) => (focusTerminal = value)}
                      onDisconnect={() => setRestoreTerminalFocus(true)}
                    />
                  )}
                </Show>
              }
            >
              {(item) => (
                <PanelHost
                  panel={item}
                  width={fullscreen() ? availableWidth() : paneResize.size()}
                  focused={activePane() === "right"}
                  onFocus={focusRightPane}
                  onTarget={(node) => {
                    panelNode = node
                    if (node) {
                      focusRightPane()
                      return
                    }
                    setActivePane("session")
                  }}
                />
              )}
            </Show>
          </Show>
        </box>
      </Show>
      <Show
        when={
          !fullscreen() &&
          (rightPane() === "terminal" || rightPane() === "panel" || rightPane() === "folder") &&
          availableWidth() >= 3
        }
      >
        <PaneResizeHandle
          resize={rightPane() === "folder" ? folderResize : paneResize}
          left={availableWidth() - (rightPane() === "folder" ? folderResize.size() : paneResize.size()) - 1}
          highlight="right"
        />
      </Show>
      <Show when={rightPane() === "sidebar" && !wide()}>
        <box
          position="absolute"
          top={0}
          left={0}
          right={0}
          bottom={0}
          alignItems="flex-end"
          backgroundColor={RGBA.fromInts(0, 0, 0, 70)}
        >
          <Sidebar sessionID={props.sessionID} />
        </box>
      </Show>
    </box>
  )
}

function within(node: Renderable | null | undefined, root: Renderable | undefined) {
  if (!root) return false
  for (let current = node; current; current = current.parent) {
    if (current === root) return true
  }
  return false
}
