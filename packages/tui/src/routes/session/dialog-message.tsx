import { createMemo } from "solid-js"
import { SessionTurn } from "@opencode/util/session-turn"
import { useRenderer, type JSX } from "@opentui/solid"
import { useData } from "../../context/data"
import { DialogSelect } from "../../ui/dialog-select"
import { useClipboard } from "../../context/clipboard"
import { useToast } from "../../ui/toast"
import { useClient } from "../../context/client"
import { errorMessage } from "../../util/error"
import { DialogFork } from "./dialog-fork"
import { usePromptRestore } from "../../prompt/restore"
import { appendToSessionPrompt } from "../../component/prompt/draft-stash"
import { useStepUndo } from "../../config/flag"
import { DialogRevertPreview } from "./dialog-revert-preview"

export function DialogMessage(props: { messageID: string; sessionID: string }) {
  const data = useData()
  const clipboard = useClipboard()
  const toast = useToast()
  const client = useClient()
  const renderer = useRenderer()
  const restorePrompt = usePromptRestore()
  const message = createMemo(() => data.session.message.get(props.sessionID, props.messageID))
  const stepUndo = useStepUndo()
  // The same numbering the server reverts by, so "step 3 of 5" names the step it would discard.
  const step = createMemo(() =>
    stepUndo() && message()?.type === "assistant"
      ? SessionTurn.steps(data.session.message.list(props.sessionID)).get(props.messageID)
      : undefined,
  )
  const later = createMemo(() => {
    const position = step()
    return position ? position.total - position.ordinal : 0
  })

  return (
    <DialogSelect
      title={step() ? `Step ${step()!.ordinal} of ${step()!.total}` : "Message Actions"}
      searchInTitle
      titlePlaceholder="Search actions"
      options={[
        {
          title: "Jump to",
          value: "message.jump",
          description: "view message in session",
          onSelect: (dialog) => dialog.clear(),
        },
        ...(step()
          ? [
              {
                title: "Undo this step and the rest",
                value: "session.revert.preview",
                description:
                  later() > 0
                    ? `also discards the ${later()} step${later() === 1 ? "" : "s"} after it, with their file changes`
                    : "discards this step and its file changes",
                onSelect: (dialog: { replace: (render: () => JSX.Element) => void }) =>
                  dialog.replace(() => (
                    <DialogRevertPreview sessionID={props.sessionID} messageID={props.messageID} />
                  )),
              },
              {
                title: "Undo context only",
                value: "session.revert.context",
                description: "drop the step from the conversation and keep every file change",
                onSelect: (dialog: { clear: () => void }) => {
                  const { sessionID, messageID } = props
                  void client.api.session.revert
                    .stage({ sessionID, messageID, files: false, experimental: { safe: true } })
                    .catch((error) =>
                      toast.show({ message: errorMessage(error), variant: "error", duration: 5000 }),
                    )
                  dialog.clear()
                },
              },
              {
                title: "Retry from this step",
                value: "session.retry.step",
                description: "undo it, then run the model again from the same point",
                onSelect: (dialog: { clear: () => void }) => {
                  const { sessionID, messageID } = props
                  void client.api.experimental.session.revert
                    .retry({ sessionID, messageID })
                    .catch((error) =>
                      toast.show({ message: errorMessage(error), variant: "error", duration: 5000 }),
                    )
                  dialog.clear()
                },
              },
            ]
          : []),
        {
          title: "Revert",
          value: "session.revert",
          description: "undo messages and file changes",
          onSelect: (dialog) => {
            const value = message()
            const { sessionID, messageID } = props
            // The composer changes only once the revert is staged, so a failed revert leaves the draft alone.
            void (async () => {
              const restored = value?.type === "user" ? await restorePrompt(value) : undefined
              await client.api.session.revert.stage({ sessionID, messageID })
              if (restored) appendToSessionPrompt(sessionID, restored, renderer.widthMethod)
            })().catch((error) => toast.show({ message: errorMessage(error), variant: "error", duration: 5000 }))
            dialog.clear()
          },
        },
        {
          title: "Copy",
          value: "message.copy",
          description: "message text to clipboard",
          onSelect: async (dialog) => {
            const value = message()
            if (!value) return
            const text =
              value.type === "user"
                ? value.text
                : value.type === "assistant"
                  ? value.content
                      .filter((content) => content.type === "text")
                      .map((content) => content.text)
                      .join("\n")
                  : "text" in value
                    ? value.text
                    : ""
            try {
              await clipboard.write(text)
              dialog.clear()
            } catch (error) {
              toast.error(error)
            }
          },
        },
        {
          title: "Fork",
          value: "session.fork",
          description: "create a new session",
          onSelect: (dialog) => {
            const value = message()
            if (!value || value.type !== "user") return
            dialog.replace(() => <DialogFork sessionID={props.sessionID} messageID={props.messageID} />)
          },
        },
      ]}
    />
  )
}
