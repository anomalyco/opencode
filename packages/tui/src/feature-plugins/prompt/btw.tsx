import { Plugin } from "@opencode/plugin/tui"
import { TextAttributes, type ScrollBoxRenderable } from "@opentui/core"
import { useKeyboard } from "@opentui/solid"
import { useTerminalDimensions } from "../../util/terminal-dimensions"
import { createMemo, createSignal, Show } from "solid-js"
import { useData } from "../../context/data"
import { DialogSideThreads } from "./btw-threads"
import { Spinner } from "../../component/spinner"
import { useConfig } from "../../config"
import { useClipboard } from "../../context/clipboard"
import { Keymap } from "../../context/keymap"
import { useTheme, useThemes } from "../../context/theme"
import { usePlugin } from "../../plugin/context"
import { DIALOG_INSET, DialogBleed, DialogFooter, DialogHeader, DialogLayout } from "../../ui/dialog"
import { createInlineMath } from "../../ui/inline-math"
import { useSessionLinks } from "../../ui/session-link"
import { useToast } from "../../ui/toast"
import { getScrollAcceleration } from "../../util/scroll"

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

    context.ui.slot({
      append: "prompt.footer.status",
      render: (input) => {
        const theme = useTheme()
        const data = useData()
        // Side threads of the session on screen, or of its main session when a thread is on screen.
        const running = createMemo(() => {
          const sessionID = input.sessionID
          if (!sessionID) return 0
          const main = data.session.sideParent(sessionID) ?? sessionID
          return data.session
            .list()
            .filter(
              (session) =>
                data.session.sideParent(session.id) === main &&
                session.id !== sessionID &&
                data.session.status(session.id) === "running",
            ).length
        })
        return (
          <Show when={pending() + running() > 0}>
            <box flexShrink={0}>
              <Spinner color={theme.hue.interactive[200]}>{running() > 1 ? `/btw ${running()}` : "/btw"}</Spinner>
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
        // Dialogs render beside PluginProvider, so Answer cannot call usePlugin().
        const plugins = usePlugin()

        // A thread is a fork of the session's current context, opened in place of the timeline.
        const ask = async (sessionID: string, question: string) => {
          setPending((count) => count + 1)
          await context.client.experimental.session.side
            .create({ sessionID, question })
            .then((thread) => {
              // Known before navigating, so its session's tab stays selected instead of a new tab opening.
              data.session.rememberSide(sessionID, thread)
              context.ui.router.navigate({ type: "session", sessionID: thread.id })
            })
            .catch((cause: unknown) => toast.error(cause))
            .finally(() => setPending((count) => count - 1))
        }
        const askNew = async (sessionID: string) => {
          const question = await context.ui.dialog.prompt({ title: "/btw", placeholder: "Ask anything" })
          if (question?.trim()) await ask(sessionID, question.trim())
        }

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
                  markdown={plugins.markdown}
                  inlineMath={plugins.inlineMath}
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
              slash: { name: "btw", arguments: true },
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
                context.ui.dialog.show(() => <DialogSideThreads sessionID={main} onNew={() => void askNew(main)} />)
              },
            },
          ],
        }))
        return null
      },
    })
  },
})

export function Answer(props: {
  question: string
  answer: string
  markdown: ReturnType<typeof usePlugin>["markdown"]
  inlineMath: ReturnType<typeof usePlugin>["inlineMath"]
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
              content={props.answer}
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
