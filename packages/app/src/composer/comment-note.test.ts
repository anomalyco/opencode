import { describe, expect, test } from "bun:test"
import { commentContextItem, formatCommentNote, parseCommentNote, readPromptPresentation } from "./comment-note"
import type { FileSelection } from "@/workspaces/files/types"
import { createMemoryComposerState } from "./state"

const durable = {
  type: "note" as const,
  origin: "example",
  label: "button#save",
  title: "button#save",
  subtitle: "Browser annotation",
  icon: "select-element",
  subject: 'the "button#save" element',
  href: "tab_00000000-0000-4000-8000-000000000000",
  comment: "Rename this",
}

const note = { ...durable, live: { subject: 'the "button#save" element (browser ref @e42)' } }

const selection = (
  startLine: number,
  endLine: number,
  side?: FileSelection["side"],
  endSide?: FileSelection["endSide"],
): FileSelection => {
  const selection: FileSelection = { startLine, startChar: 0, endLine, endChar: 0 }

  if (side) selection.side = side

  if (endSide) selection.endSide = endSide

  return selection
}

describe("file comment notes", () => {
  test.each<{ selection?: FileSelection; note: string }>([
    { selection: undefined, note: "this file" },
    { selection: selection(5, 5), note: "line 5" },
    { selection: selection(5, 5, "additions"), note: "line 5 (new version)" },
    { selection: selection(5, 5, "deletions"), note: "line 5 (old version)" },
    { selection: selection(5, 8, "additions"), note: "lines 5 through 8 (new version)" },
    { selection: selection(5, 8, "deletions"), note: "lines 5 through 8 (old version)" },
    {
      selection: selection(5, 8, "deletions", "additions"),
      note: "lines 5 (old version) through 8 (new version)",
    },
  ])("names $note", ({ selection, note: range }) => {
    const text = formatCommentNote({ path: "src/a.ts", selection, comment: "Why?" })

    expect(text).toBe(`The user made the following comment regarding ${range} of src/a.ts: Why?`)
    expect(parseCommentNote(text)).toEqual(
      selection ? { path: "src/a.ts", selection, comment: "Why?" } : { path: "src/a.ts", comment: "Why?" },
    )
  })

  test("keeps a path and comment that mention ' of ' or contain newlines", () => {
    const text = formatCommentNote({
      path: "docs/parts of speech.ts",
      selection: selection(2, 2, "deletions"),
      comment: "First line\nSecond line",
    })

    expect(parseCommentNote(text)).toEqual({
      path: "docs/parts of speech.ts",
      selection: selection(2, 2, "deletions"),
      comment: "First line\nSecond line",
    })
  })
})

describe("plugin notes", () => {
  test("read from message metadata beside file comments and skip malformed entries", () => {
    // Metadata a build before plugin notes sent for a browser element comment.
    const browser = {
      type: "browser",
      tabID: "tab_00000000-0000-4000-8000-000000000000",
      url: "http://localhost:5173/settings",
      title: "Settings",
      element: {
        ref: "e42",
        selector: "#settings > button.primary",
        label: "button.primary",
        role: "button",
        name: "Save",
        text: "Save",
      },
      comment: "Match @src/button.css",
    }

    const value = readPromptPresentation({
      displayText: "hi",
      comments: [
        note,
        { ...note, label: 42 },
        browser,
        { ...browser, element: { label: "button" } },
        { path: "src/app.ts", comment: "Keep" },
      ],
    })

    expect(value?.comments).toEqual([
      note,
      {
        type: "note",
        origin: "browser",
        label: "button.primary",
        icon: "select-element",
        subject:
          'the "button.primary" element in browser tab tab_00000000-0000-4000-8000-000000000000 at http://localhost:5173/settings (role button; accessible name "Save"; selector "#settings > button.primary")',
        href: "tab_00000000-0000-4000-8000-000000000000",
        comment: "Match @src/button.css",
      },
      { path: "src/app.ts", comment: "Keep" },
    ])
  })

  test("update and detach by commentID reach notes as well as file comments", () => {
    const context = createMemoryComposerState().context
    context.add({ type: "file", path: "src/app.ts", comment: "Keep", commentID: "file" })
    context.add({ ...note, commentID: "note" })
    context.updateComment("note", { comment: "Rename that" })
    context.updateComment("file", { comment: "Keep this" })
    expect(context.items().map((item) => [item.commentID, item.comment])).toEqual([
      ["file", "Keep this"],
      ["note", "Rename that"],
    ])
    context.removeComment("note")
    expect(context.items().map((item) => item.commentID)).toEqual(["file"])
  })

  test("return to the composer without their live part", () => {
    expect(commentContextItem(note)).toEqual({ ...durable, commentID: expect.any(String) })
  })
})
