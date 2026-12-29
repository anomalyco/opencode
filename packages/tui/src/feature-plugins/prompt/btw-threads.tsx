import { createMemo, createSignal, onMount } from "solid-js"
import { DialogSelect } from "../../ui/dialog-select"
import { useDialog } from "../../ui/dialog"
import { useClient } from "../../context/client"
import { useData } from "../../context/data"
import { Keymap } from "../../context/keymap"
import { useRoute } from "../../context/route"
import { useTheme } from "../../context/theme"
import { useToast } from "../../ui/toast"
import { Locale } from "../../util/locale"
import { sessionStatusGutter } from "../../component/dialog-session-list"

const NEW = "new"

/** A session's /btw side threads, newest first, under a row that asks a new question. */
export function DialogSideThreads(props: {
  sessionID: string
  current?: string
  unread: (threadID: string) => boolean
  onOpen: (threadID: string) => void
  onDelete?: (threadID: string) => void
  onNew: () => void
}) {
  const dialog = useDialog()
  const client = useClient()
  const data = useData()
  const route = useRoute()
  const theme = useTheme().surface("dialog")
  const toast = useToast()
  const shortcuts = Keymap.useShortcuts()
  const [toDelete, setToDelete] = createSignal<string>()

  onMount(() => {
    dialog.setSize("large")
    // Session events keep the loaded threads current; this loads the ones asked before the TUI started.
    void client.api.experimental.session.side
      .list({ sessionID: props.sessionID })
      .then((threads) => threads.forEach((thread) => data.session.rememberSide(props.sessionID, thread)))
      .catch(toast.error)
  })

  const threads = createMemo(() =>
    data.session
      .list()
      .filter((session) => data.session.sideParent(session.id) === props.sessionID)
      .sort((a, b) => b.time.updated - a.time.updated || b.time.created - a.time.created),
  )
  const options = createMemo(() => [
    { title: "New question…", value: NEW, category: "Ask" },
    ...threads().map((thread) => {
      const deleting = toDelete() === thread.id
      const attention = (data.session.permission.list(thread.id)?.length ?? 0) > 0 ? ("permission" as const) : false
      const unread = props.unread(thread.id)
      return {
        title: deleting ? `Press ${shortcuts.get("session.delete")} again to confirm` : (thread.title ?? "/btw"),
        value: thread.id,
        category: "Side questions",
        footer: Locale.datetime(thread.time.created),
        bg: deleting ? theme.background.action.destructive.focused : undefined,
        fg: deleting ? theme.text.action.destructive.focused : undefined,
        gutter: sessionStatusGutter(
          theme,
          attention,
          data.session.status(thread.id) === "running",
          unread ? () => <text fg={theme.text.feedback.info.base}>●</text> : undefined,
        ),
      }
    }),
  ])

  return (
    <DialogSelect
      title="/btw"
      placeholder="Search side questions"
      options={options()}
      current={props.current ?? (route.data.type === "session" ? route.data.sessionID : undefined)}
      onMove={() => setToDelete(undefined)}
      onSelect={(option) => {
        dialog.clear()
        if (option.value === NEW) return props.onNew()
        props.onOpen(option.value)
      }}
      actions={[
        {
          command: "session.delete",
          title: "delete",
          onTrigger: (option: { value: string }) => {
            if (option.value === NEW) return
            if (toDelete() !== option.value) return setToDelete(option.value)
            setToDelete(undefined)
            // Leave the thread before it goes, so the main session stays visible.
            props.onDelete?.(option.value)
            if (route.data.type === "session" && route.data.sessionID === option.value)
              route.navigate({ type: "session", sessionID: props.sessionID })
            void client.api.session.remove({ sessionID: option.value }).catch(toast.error)
          },
        },
      ]}
    />
  )
}
