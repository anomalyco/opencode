import { Plugin } from "@opencode/plugin/tui"
import type { PanelInput } from "@opencode/plugin/tui/context"
import { TextAttributes, type ScrollBoxRenderable } from "@opentui/core"
import { useKeyboard } from "@opentui/solid"
import { useTerminalDimensions } from "../../util/terminal-dimensions"
import { createEffect, createMemo, createSignal, Match, onCleanup, Show, Switch } from "solid-js"
import { createStore } from "solid-js/store"
import { useClient } from "../../context/client"
import { useData } from "../../context/data"
import { useLocal } from "../../context/local"
import { useMedia } from "../../context/media"
import { useOptionalPanel } from "../../context/panel"
import { DialogSideThreads } from "./btw-threads"
import { Session } from "../../routes/session"
import { Spinner } from "../../component/spinner"
import { useConfig } from "../../config"
import { useClipboard } from "../../context/clipboard"
import { Keymap } from "../../context/keymap"
import { useTheme, useThemes } from "../../context/theme"
import { usePlugin } from "../../plugin/context"
import { SlotRoot } from "../../plugin/render"
import { DIALOG_INSET, DialogBleed, DialogFooter, DialogHeader, DialogLayout, useDialog } from "../../ui/dialog"
import { createInlineMath } from "../../ui/inline-math"
import { useSessionLinks } from "../../ui/session-link"
import { useToast } from "../../ui/toast"
import { getScrollAcceleration } from "../../util/scroll"

const PANEL_PREFIX = "btw:"
const panelName = (threadID: string) => `${PANEL_PREFIX}${threadID}`
const panelThreadID = (name: string | undefined) =>
  name?.startsWith(PANEL_PREFIX) ? name.slice(PANEL_PREFIX.length) : undefined

// session.generate exposes the session's tools but runs no tool loop, so a
// tool call would surface as an empty answer.
const instructions = [
  "The user is asking a quick side question about the conversation so far.",
  "Answer directly and concisely in markdown from what you already know.",
  "Do not call any tools and do not take any actions.",
].join(" ")

export default Plugin.define({
  id: "opencode.btw",
  setup(context) {
    const [pending, setPending] = createSignal(0)
    const [unread, setUnread] = createStore<Record<string, boolean | undefined>>({})
    const loaded = new Set<string>()
    let focusOpenPanel: (() => void) | undefined
    let openPicker: ((main: string) => void) | undefined

    const openThreadID = (main: string) => {
      const current = context.ui.panel.current()
      if (current?.sessionID !== main) return
      return panelThreadID(current.name)
    }

    const openThread = (main: string, threadID: string) => {
      setUnread(threadID, undefined)
      const route = context.ui.router.current()
      if (route.type === "session" && route.sessionID === main && openThreadID(main) === threadID) {
        focusOpenPanel?.()
        return
      }
      if (route.type !== "session" || route.sessionID !== main) {
        context.ui.router.navigate({ type: "session", sessionID: main })
      }
      if (context.ui.panel.open(panelName(threadID))) return
      context.ui.router.navigate({ type: "session", sessionID: threadID })
    }

    const closeThread = (threadID: string) => {
      if (panelThreadID(context.ui.panel.current()?.name) === threadID) context.ui.panel.close()
    }

    const isVisible = (threadID: string) => {
      const route = context.ui.router.current()
      if (route.type !== "session") return false
      if (route.sessionID === threadID) return true
      return openThreadID(route.sessionID) === threadID
    }

    context.ui.slot({
      append: "session.panel",
      render: (panel) => {
        const threadID = createMemo(() => panelThreadID(panel.name))
        return (
          <Show when={threadID()} keyed>
            {(id) => (
              <SideThreadPanel
                threadID={id}
                panel={panel}
                onSeen={() => setUnread(id, undefined)}
                onRegisterFocus={(fn) => {
                  focusOpenPanel = fn
                }}
                onOpenThreads={() => openPicker?.(panel.sessionID)}
              />
            )}
          </Show>
        )
      },
    })

    context.ui.slot({
      append: "prompt.footer.status",
      render: (input) => {
        const theme = useTheme()
        const data = useData()
        const [hovered, setHovered] = createSignal(false)
        const isMain = createMemo(() => !!input.sessionID && !data.session.sideParent(input.sessionID))
        const threads = createMemo(() => {
          const sessionID = input.sessionID
          if (!sessionID || !isMain()) return []
          return data.session.list().filter((session) => data.session.sideParent(session.id) === sessionID)
        })
        const shown = createMemo(() => (input.sessionID ? openThreadID(input.sessionID) : undefined))
        const hidden = createMemo(() => threads().filter((thread) => thread.id !== shown()))
        const running = createMemo(() => hidden().filter((thread) => data.session.status(thread.id) === "running"))
        const attention = createMemo(() =>
          hidden().filter((thread) => (data.session.permission.list(thread.id)?.length ?? 0) > 0),
        )
        const unreadThreads = createMemo(() => hidden().filter((thread) => unread[thread.id] === true))
        const busyCount = createMemo(() => (isMain() ? pending() + running().length : 0))
        const label = (count: number) => (count > 1 ? `/btw ${count}` : "/btw")
        const activate = () => {
          const sessionID = input.sessionID
          if (!sessionID) return
          const target =
            attention().length === 1
              ? attention()[0]
              : attention().length === 0 && unreadThreads().length === 1
                ? unreadThreads()[0]
                : attention().length === 0 && unreadThreads().length === 0 && running().length === 1
                  ? running()[0]
                  : undefined
          if (target) {
            openThread(sessionID, target.id)
            return
          }
          openPicker?.(sessionID)
        }
        return (
          <Show
            when={
              busyCount() > 0 ||
              attention().length > 0 ||
              unreadThreads().length > 0 ||
              (!shown() && threads().length > 0)
            }
          >
            <box
              id="btw-footer-status"
              flexShrink={0}
              onMouseOver={() => setHovered(true)}
              onMouseOut={() => setHovered(false)}
              onMouseUp={(event) => {
                if (event.button !== 0) return
                event.stopPropagation()
                activate()
              }}
            >
              <Switch>
                <Match when={attention().length > 0}>
                  <text fg={hovered() ? theme.text.base : theme.text.feedback.warning.base} wrapMode="none">
                    <span style={{ attributes: TextAttributes.BOLD }}>!</span> {label(attention().length)}
                  </text>
                </Match>
                <Match when={busyCount() > 0}>
                  <Spinner color={theme.text.feedback.info.base}>{label(busyCount())}</Spinner>
                </Match>
                <Match when={unreadThreads().length > 0}>
                  <text fg={hovered() ? theme.text.base : theme.text.feedback.info.base} wrapMode="none">
                    ● {label(unreadThreads().length)}
                  </text>
                </Match>
                <Match when={true}>
                  <text fg={hovered() ? theme.text.base : theme.text.muted} wrapMode="none">
                    {label(threads().length)}
                  </text>
                </Match>
              </Switch>
            </box>
          </Show>
        )
      },
    })

    context.ui.slot({
      append: "app",
      render() {
        const toast = useToast()
        const data = useData()
        const client = useClient()
        // Dialogs render beside PluginProvider, so Answer cannot call usePlugin().
        const plugins = usePlugin()

        const markUnread = (sessionID: string) => {
          if (!data.session.sideParent(sessionID) || isVisible(sessionID)) return
          setUnread(sessionID, true)
        }
        onCleanup(context.data.on("session.execution.succeeded", (event) => markUnread(event.data.sessionID)))
        onCleanup(context.data.on("session.execution.failed", (event) => markUnread(event.data.sessionID)))
        onCleanup(context.data.on("permission.asked", (event) => markUnread(event.data.sessionID)))
        onCleanup(
          context.data.on("session.deleted", (event) => {
            setUnread(event.data.sessionID, undefined)
            closeThread(event.data.sessionID)
          }),
        )

        // Load prior side threads once per visited session when the flag is on so the footer chip stays accurate.
        createEffect(() => {
          if (client.connection.status() !== "connected") return
          const route = context.ui.router.current()
          if (route.type !== "session") return
          const session = data.session.get(route.sessionID)
          if (!session || session.parentID || data.session.sideParent(session.id)) return
          if (!data.location.flag("side_threads", session.location)) return
          if (loaded.has(session.id)) return
          loaded.add(session.id)
          void context.client.experimental.session.side
            .list({ sessionID: session.id })
            .then((threads) => threads.forEach((thread) => data.session.rememberSide(session.id, thread)))
            .catch(() => loaded.delete(session.id))
        })

        // A thread is a fork of the session's current context, opened in the session's side panel.
        const ask = async (sessionID: string, question: string) => {
          setPending((count) => count + 1)
          await context.client.experimental.session.side
            .create({ sessionID, question })
            .then((thread) => {
              data.session.rememberSide(sessionID, thread)
              const route = context.ui.router.current()
              if (
                route.type === "session" &&
                (route.sessionID === sessionID || data.session.sideParent(route.sessionID) === sessionID)
              ) {
                openThread(sessionID, thread.id)
              }
            })
            .catch((cause: unknown) => toast.error(cause))
            .finally(() => setPending((count) => count - 1))
        }
        const askNew = async (sessionID: string) => {
          const question = await context.ui.dialog.prompt({ title: "/btw", placeholder: "Ask anything" })
          if (question?.trim()) await ask(sessionID, question.trim())
        }
        const showPicker = (main: string) => {
          context.ui.dialog.show(() => (
            <DialogSideThreads
              sessionID={main}
              current={openThreadID(main)}
              unread={(id) => unread[id] === true}
              onOpen={(id) => openThread(main, id)}
              onDelete={closeThread}
              onNew={() => void askNew(main)}
            />
          ))
        }
        openPicker = showPicker
        onCleanup(() => {
          if (openPicker === showPicker) openPicker = undefined
        })

        // Without side threads, /btw answers once in a dialog from the session's context.
        const answer = async (sessionID: string, question: string) => {
          setPending((count) => count + 1)
          await context.client.session
            .generate({ sessionID, prompt: [instructions, question].join("\n\n") })
            .then((result) => {
              context.ui.dialog.show(() => (
                <Answer
                  question={question}
                  answer={result.text.trim()}
                  sessionID={sessionID}
                  markdown={plugins.markdown}
                  inlineMath={plugins.inlineMath}
                  preprocess={plugins.preprocessMarkdown}
                />
              ))
              context.ui.dialog.set({ size: "large", centered: true })
            })
            .catch((cause: unknown) => toast.error(cause))
            .finally(() => setPending((count) => count - 1))
        }

        context.keymap.layer(() => ({
          mode: "global",
          commands: [
            {
              id: "session.aside",
              title: "Ask a side question",
              description: "Ask about the session in a side thread, without adding to the conversation",
              group: "Session",
              palette: true,
              slash: { name: "btw", aliases: ["side"], arguments: true },
              async run(input) {
                const route = context.ui.router.current()
                if (route.type !== "session") {
                  toast.show({ message: "Open a session first", variant: "warning" })
                  return
                }
                const session = data.session.get(route.sessionID)
                const question = input?.trim()
                if (!data.location.flag("side_threads", session?.location)) {
                  const asked =
                    question || (await context.ui.dialog.prompt({ title: "/btw", placeholder: "Ask anything" }))
                  if (asked) await answer(route.sessionID, asked)
                  return
                }
                const main = data.session.sideParent(route.sessionID) ?? route.sessionID
                if (question) return ask(main, question)
                showPicker(main)
              },
            },
          ],
        }))
        return null
      },
    })
  },
})

function SideThreadPanel(props: {
  threadID: string
  panel: PanelInput
  onSeen: () => void
  onRegisterFocus: (fn: (() => void) | undefined) => void
  onOpenThreads: () => void
}) {
  const local = useLocal()
  const dialog = useDialog()
  const media = useMedia()
  const panels = useOptionalPanel()
  const canSplit = () => panels?.canSplit() ?? false

  props.onSeen()
  props.onRegisterFocus(props.panel.focus)
  onCleanup(() => props.onRegisterFocus(undefined))

  createEffect(() => {
    if (props.panel.focused) {
      props.onSeen()
      local.session.focus(props.threadID)
      return
    }
    if (local.session.focused() === props.threadID) local.session.focus(undefined)
  })
  onCleanup(() => {
    if (local.session.focused() === props.threadID) local.session.focus(undefined)
  })

  // Always allow closing or expanding the panel without interrupting a running thread.
  Keymap.createLayer(() => ({
    mode: "global",
    commands: [
      {
        id: "btw.close",
        title: "Close /btw side thread",
        group: "Session",
        palette: true,
        bind: false,
        run: () => {
          dialog.clear()
          props.panel.close()
        },
      },
      {
        id: "btw.toggle_fullscreen",
        title: props.panel.presentation === "fullscreen" ? "Dock /btw side thread" : "Expand /btw side thread",
        group: "Session",
        palette: true,
        bind: false,
        enabled: canSplit,
        run: () => {
          dialog.clear()
          props.panel.toggleFullscreen()
        },
      },
    ],
  }))
  // In fullscreen, SessionFrame disables pane.focus.left; let it return to the main session even while running.
  Keymap.createLayer(() => ({
    mode: "global",
    priority: 1,
    enabled: () => props.panel.presentation === "fullscreen" && dialog.stack.length === 0 && !media.viewer(),
    commands: [
      {
        id: "pane.focus.left",
        title: "Back to main session",
        group: "Session",
        run: props.panel.close,
      },
    ],
  }))

  return (
    <SlotRoot>
      <Session
        sessionID={props.threadID}
        presentation={props.panel.presentation}
        width={props.panel.width}
        verticalTabsWidth={0}
        promptMuted={!props.panel.focused}
        sidebarVisible={false}
        onToggleSidebar={() => undefined}
        onClose={props.panel.close}
        onToggleFullscreen={canSplit() ? props.panel.toggleFullscreen : undefined}
        onOpenThreads={props.onOpenThreads}
      />
    </SlotRoot>
  )
}

export function Answer(props: {
  question: string
  answer: string
  sessionID: string
  markdown: ReturnType<typeof usePlugin>["markdown"]
  inlineMath: ReturnType<typeof usePlugin>["inlineMath"]
  preprocess: ReturnType<typeof usePlugin>["preprocessMarkdown"]
}) {
  const toast = useToast()
  const clipboard = useClipboard()
  const theme = useTheme().surface("dialog")
  const overlay = useTheme()
  const syntax = useThemes().currentSyntax
  const config = useConfig().data
  const links = useSessionLinks()
  const math = createInlineMath(() => props.inlineMath())
  const dimensions = useTerminalDimensions()
  const maxHeight = createMemo(() => Math.max(8, Math.floor(dimensions().height * 0.6)))
  const [copied, setCopied] = createSignal(false)
  let scroll: ScrollBoxRenderable | undefined

  const copy = () => {
    void clipboard
      .write(props.answer)
      .then(() => setCopied(true))
      .catch(toast.error)
  }

  Keymap.createLayer(() => ({
    mode: "modal",
    commands: [{ bind: "c", title: "Copy answer", group: "Dialog", run: copy }],
  }))

  useKeyboard((event) => {
    if (!scroll) return
    if (event.name === "up" || event.name === "k") return scroll.scrollBy(-1)
    if (event.name === "down" || event.name === "j") return scroll.scrollBy(1)
    if (event.name === "pageup") return scroll.scrollBy(-maxHeight())
    if (event.name === "pagedown") return scroll.scrollBy(maxHeight())
    if (event.name === "home") return scroll.scrollTo(0)
    if (event.name === "end") return scroll.scrollTo(scroll.scrollHeight)
  })

  return (
    <DialogLayout
      header={
        <DialogHeader
          gap={2}
          titleView={
            <text attributes={TextAttributes.BOLD} fg={theme.text.base} flexShrink={0}>
              /btw
            </text>
          }
        >
          <text fg={theme.text.muted} wrapMode="none" flexGrow={1} truncate>
            {props.question.replace(/\s+/g, " ")}
          </text>
        </DialogHeader>
      }
      footer={{
        actions: {
          primary: [
            copied()
              ? { title: "✓ copied", color: theme.text.feedback.success.base, onTrigger: copy }
              : { title: "copy response", key: "c", onTrigger: copy },
          ],
        },
      }}
      legacyFooter={
        <DialogFooter
          actions={{
            secondary: [
              copied()
                ? { title: "✓ copied", color: theme.text.feedback.success.base, onTrigger: copy }
                : { title: "copy", key: "c", onTrigger: copy },
              { title: "scroll", key: "j/k ↑/↓" },
            ],
          }}
        />
      }
    >
      <DialogBleed>
        <scrollbox
          ref={(element: ScrollBoxRenderable) => (scroll = element)}
          maxHeight={maxHeight()}
          contentOptions={{ minHeight: 0 }}
          backgroundColor={overlay.background.raised.high}
          scrollbarOptions={{ visible: false }}
          scrollAcceleration={getScrollAcceleration(config)}
        >
          <box paddingLeft={DIALOG_INSET} paddingRight={DIALOG_INSET} paddingTop={1} paddingBottom={1}>
            <markdown
              ref={(renderable) => {
                links(renderable)
                math(renderable)
              }}
              syntaxStyle={syntax()}
              renderBlock={props.markdown()}
              content={props.preprocess(props.answer, { streaming: false, sessionID: props.sessionID })}
              conceal
              tableOptions={{ style: "grid", cellPaddingX: 1, borderColor: overlay.border.base }}
              fg={overlay.markdown.text}
              bg={overlay.background.raised.high}
            />
          </box>
        </scrollbox>
      </DialogBleed>
    </DialogLayout>
  )
}
