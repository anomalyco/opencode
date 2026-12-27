import { createMemo, createResource, createSignal, For, Match, Show, Switch } from "solid-js"
import { createStore } from "solid-js/store"
import type { SessionRevertPreviewWarningCode } from "@opencode/client"
import { Keymap } from "../../context/keymap"
import { useTheme } from "../../context/theme"
import { useClient } from "../../context/client"
import { useData } from "../../context/data"
import { useToast } from "../../ui/toast"
import { DialogButtons, DialogHeader, DialogLayout, useDialog } from "../../ui/dialog"
import { FilePath } from "../../ui/file-path"
import { Spinner } from "../../component/spinner"
import { errorMessage } from "../../util/error"
import { statusLabel } from "../../component/dialog-workspace-file-changes"

type Choice = "cancel" | "context" | "files"

/** Rows shown per list, so a long rollback cannot push the buttons off a short terminal. */
const LISTED = 5
const listed = <T,>(items: readonly T[]) => items.slice(0, LISTED)

const WARNINGS: Record<SessionRevertPreviewWarningCode, "error" | "warning"> = {
  "snapshot-missing": "warning",
  "snapshot-unavailable": "warning",
  "external-side-effects": "warning",
  "unsettled-tool-calls": "warning",
  "spans-compaction": "warning",
  "spans-subagents": "warning",
  "session-running": "error",
}

function Rest(props: { total: number }) {
  const theme = useTheme().surface("dialog")
  return (
    <Show when={props.total > LISTED}>
      <text fg={theme.text.muted}>+{props.total - LISTED} more</text>
    </Show>
  )
}

/**
 * What a rollback to `messageID` would discard, shown before anything is applied. The preview is a
 * read: the server computes it without touching session state or the working tree, so opening this
 * dialog and cancelling leaves the session exactly as it was.
 */
export function DialogRevertPreview(props: { sessionID: string; messageID: string }) {
  const dialog = useDialog()
  const theme = useTheme().surface("dialog")
  const client = useClient()
  const data = useData()
  const toast = useToast()
  const [store, setStore] = createStore({ active: 0 })
  const [applying, setApplying] = createSignal(false)

  const [preview, { refetch }] = createResource(
    () => ({ sessionID: props.sessionID, messageID: props.messageID }),
    (input) =>
      client.api.experimental.session.revert
        .preview({ sessionID: input.sessionID, messageID: input.messageID }),
  )

  // The transcript's newest step when the preview was computed. A step that lands after it means the
  // preview now understates what would be discarded, so it is refetched rather than applied.
  const stale = createMemo(() => {
    const head = preview()?.head
    if (!head) return false
    const messages = data.session.message.list(props.sessionID)
    return messages.findLast((message) => message.type === "assistant")?.id !== head
  })

  const apply = (files: boolean) => {
    if (applying()) return
    setApplying(true)
    void (async () => {
      const error = await client.api.session.revert
        .stage({ sessionID: props.sessionID, messageID: props.messageID, files, experimental: { safe: true } })
        .then(
          () => undefined,
          (error) => error,
        )
      setApplying(false)
      if (error) {
        toast.show({ message: errorMessage(error), variant: "error", duration: 8000 })
        return
      }
      dialog.clear()
    })()
  }

  const choose = (choice: Choice) => {
    if (choice === "cancel") {
      dialog.clear()
      return
    }
    if (stale()) {
      void refetch()
      toast.show({ message: "The session moved on; reread what would be reverted", variant: "warning" })
      return
    }
    apply(choice === "files")
  }

  const choices = createMemo((): readonly { label: string; choice: Choice }[] => [
    { label: "Undo all", choice: "files" },
    { label: "Context only", choice: "context" },
    { label: "Cancel", choice: "cancel" },
  ])

  const move = (delta: number) =>
    setStore("active", (current) => (current + delta + choices().length) % choices().length)

  Keymap.createLayer(() => ({
    mode: "modal",
    commands: [
      {
        bind: "return",
        title: "Confirm rollback",
        group: "Dialog",
        run: () => choose(choices()[store.active]!.choice),
      },
      { bind: "left", title: "Previous option", group: "Dialog", run: () => move(-1) },
      { bind: "right", title: "Next option", group: "Dialog", run: () => move(1) },
      { bind: "tab", title: "Next option", group: "Dialog", run: () => move(1) },
      { bind: "shift+tab", title: "Previous option", group: "Dialog", run: () => move(-1) },
      { bind: "escape", title: "Cancel", group: "Dialog", run: () => choose("cancel") },
    ],
  }))

  const target = () => preview()?.target
  const title = createMemo(() => {
    const step = target()
    if (!step) return "Revert messages"
    return `Revert to before step ${step.ordinal} of ${step.total}`
  })

  return (
    <DialogLayout
      header={<DialogHeader title={title()} />}
      buttons={
        <DialogButtons
          buttons={choices().map((item) => ({ label: item.label, run: () => choose(item.choice) }))}
          active={store.active}
          onActive={(index) => setStore("active", index)}
        />
      }
    >
      <Switch>
        <Match when={preview.loading}>
          <Spinner color={theme.text.muted}>Reading what would be reverted…</Spinner>
        </Match>
        <Match when={preview.error}>
          <text fg={theme.text.feedback.error.base}>{errorMessage(preview.error)}</text>
        </Match>
        <Match when={preview()}>
          {(info) => (
            <box flexDirection="column" gap={1}>
              <box flexDirection="column">
                <text fg={theme.text.muted}>
                  Discards{" "}
                  <span style={{ fg: theme.text.base }}>
                    {info().messages.steps} step{info().messages.steps === 1 ? "" : "s"}
                  </span>
                  <Show when={info().messages.user > 0}>
                    <span style={{ fg: theme.text.muted }}>
                      {" "}
                      and {info().messages.user} prompt{info().messages.user === 1 ? "" : "s"}
                    </span>
                  </Show>
                  <Show when={info().tools.total > 0}>
                    <span style={{ fg: theme.text.muted }}>
                      {" "}
                      · {info().tools.total} tool call{info().tools.total === 1 ? "" : "s"}
                    </span>
                  </Show>
                </text>
                <text fg={theme.text.muted}>
                  Execution resumes from{" "}
                  <span style={{ fg: theme.text.base }}>
                    {target() ? `the end of step ${Math.max(0, target()!.ordinal - 1)}` : "the message before it"}
                  </span>
                  {target() && target()!.ordinal === 1 ? " — the prompt that opened the turn" : ""}
                </text>
              </box>

              <Show when={info().steps.length > 0}>
                <box flexDirection="column">
                  <text fg={theme.text.muted}>Steps</text>
                  <For each={listed(info().steps)}>
                    {(step) => (
                      <box flexDirection="row" gap={1} flexShrink={0}>
                        <text fg={theme.text.muted}>{`${step.turn}.${step.ordinal}`}</text>
                        <text fg={theme.text.base}>{step.summary}</text>
                        <Show when={step.status === "failed"}>
                          <text fg={theme.text.feedback.error.base}>✗</text>
                        </Show>
                        <Show when={step.status === "running"}>
                          <text fg={theme.text.feedback.warning.base}>running</text>
                        </Show>
                      </box>
                    )}
                  </For>
                  <Rest total={info().steps.length} />
                </box>
              </Show>

              <Show when={info().files.length > 0}>
                <box flexDirection="column">
                  <text fg={theme.text.muted}>
                    Files restored ({info().files.length})
                    <Show when={info().mode === "context"}>
                      <span style={{ fg: theme.text.feedback.warning.base }}> — kept as they are in this mode</span>
                    </Show>
                  </text>
                  <For each={listed(info().files)}>
                    {(file) => (
                      <box flexDirection="row" gap={1} flexShrink={0}>
                        <text fg={theme.text.muted}>{statusLabel(file.status)}</text>
                        <FilePath value={file.file} maxWidth={40} fg={theme.text.base} />
                        <Show when={file.additions > 0}>
                          <text fg={theme.diff.text.added}>+{file.additions}</text>
                        </Show>
                        <Show when={file.deletions > 0}>
                          <text fg={theme.diff.text.removed}>-{file.deletions}</text>
                        </Show>
                      </box>
                    )}
                  </For>
                  <Rest total={info().files.length} />
                </box>
              </Show>

              <Show when={info().conflicts.length > 0}>
                <box flexDirection="column">
                  <text fg={theme.text.feedback.error.base}>Changed since — Undo all is refused</text>
                  <For each={listed(info().conflicts)}>
                    {(file) => <FilePath value={file} maxWidth={48} fg={theme.text.feedback.error.base} />}
                  </For>
                  <Rest total={info().conflicts.length} />
                </box>
              </Show>

              <Show when={info().warnings.length > 0}>
                <box flexDirection="column">
                  <For each={info().warnings}>
                    {(warning) => (
                      <text
                        fg={
                          WARNINGS[warning.code] === "error"
                            ? theme.text.feedback.error.base
                            : theme.text.feedback.warning.base
                        }
                      >
                        {warning.message}
                      </text>
                    )}
                  </For>
                </box>
              </Show>

              <Show when={stale()}>
                <text fg={theme.text.feedback.warning.base}>
                  A step finished after this was read. Confirming rereads it first.
                </text>
              </Show>
              <Show when={applying()}>
                <Spinner color={theme.text.muted}>Reverting…</Spinner>
              </Show>
            </box>
          )}
        </Match>
      </Switch>
    </DialogLayout>
  )
}
