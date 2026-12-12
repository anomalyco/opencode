import { expect, test } from "bun:test"
import { createRoot } from "solid-js"
import { createStore } from "solid-js/store"
import type { ComposerAttachment, ComposerPersistedState } from "@/composer/types"
import { createComposerEditor } from "@/composer/editor/interaction"

const shot: ComposerAttachment = {
  type: "path",
  id: "shot",
  filename: "shot.png",
  mime: "image/png",
  path: "/shot.png",
}

const notes: ComposerAttachment = { type: "path", id: "notes", filename: "notes.txt", mime: "text/plain", path: "/n" }

const mention = {
  type: "attachment" as const,
  attachmentID: "shot",
  filename: "shot.png",
  mime: "image/png",
  content: "@shot.png",
  start: 4,
  end: 13,
}

test("asks before removing a mentioned attachment, and removes it with its mentions only once confirmed", async () => {
  const value = setup()

  try {
    value.editor.removeAttachment("shot")
    expect(value.asked).toEqual(["shot.png"])
    expect(value.editor.attachments().map((item) => item.id)).toEqual(["shot", "notes"])

    value.answer(false)
    await Promise.resolve()
    expect(value.editor.attachments().map((item) => item.id)).toEqual(["shot", "notes"])
    expect(value.editor.value()).toBe("see @shot.png here")

    value.editor.removeAttachment("shot")
    value.answer(true)
    await Promise.resolve()
    expect(value.editor.attachments().map((item) => item.id)).toEqual(["notes"])
    expect(value.editor.value()).toBe("see here")
  } finally {
    value.dispose()
  }
})

test("removes an attachment nothing mentions without asking", () => {
  const value = setup()

  try {
    value.editor.removeAttachment("notes")
    expect(value.asked).toEqual([])
    expect(value.editor.attachments().map((item) => item.id)).toEqual(["shot"])
  } finally {
    value.dispose()
  }
})

function setup() {
  return createRoot((dispose) => {
    const asked: string[] = []
    let answer = (_confirmed: boolean) => {}

    const store = createStore<ComposerPersistedState>({
      prompt: [
        { type: "text", content: "see ", start: 0, end: 4 },
        mention,
        { type: "text", content: " here", start: 13, end: 18 },
        shot,
        notes,
      ],
      cursor: 18,
      context: { items: [] },
    })

    const editor = createComposerEditor({
      store,
      commands: () => [],
      context: () => [],
      searchContextFiles: () => [],
      confirmAttachmentRemove: (attachment) => {
        asked.push(attachment.filename)

        return new Promise<boolean>((resolve) => {
          answer = resolve
        })
      },
      view: { submit: { stopping: () => false, onSubmit() {}, onStop() {} } },
    })

    return { editor, asked, answer: (confirmed: boolean) => answer(confirmed), dispose }
  })
}
