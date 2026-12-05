import { describe, expect, test } from "bun:test"
import type { PromptFileAttachment } from "@opencode/client/promise"
import { attached, deduplicateAttached, typeLabel } from "./message-file"

function file(source: PromptFileAttachment["source"], mention = false): PromptFileAttachment {
  const item: PromptFileAttachment = {
    data: "",
    mime: "text/plain",
    source,
  }

  if (mention) item.mention = { text: "@README.md", start: 0, end: 10 }

  return item
}

describe("message-file", () => {
  test("only treats data-backed files without mentions as attachments", () => {
    expect(attached(file({ type: "inline" }))).toBe(true)
    expect(attached(file({ type: "uri", uri: "data:text/plain;base64,SGVsbG8=" }))).toBe(true)
    expect(attached(file({ type: "uri", uri: "blob:http://localhost/image-1" }))).toBe(true)
    expect(attached(file({ type: "uri", uri: "file:///repo/README.md" }))).toBe(false)
    expect(attached(file({ type: "inline" }, true))).toBe(false)
    expect(
      attached({
        data: "AAA",
        mime: "image/png",
        source: { type: "inline" },
        name: "shot.png",
        mention: { text: "@shot.png", start: 0, end: 9 },
      }),
    ).toBe(true)
    expect(
      attached({
        data: "JVBERg==",
        mime: "application/pdf",
        source: { type: "inline" },
        name: "spec.pdf",
        mention: { text: "@spec.pdf", start: 0, end: 9 },
      }),
    ).toBe(true)
  })

  test("deduplicates repeated mentions of the same attached media", () => {
    const first: PromptFileAttachment = {
      data: "AAA",
      mime: "image/png",
      source: { type: "inline" },
      name: "shot.png",
      mention: { text: "@shot.png", start: 0, end: 9 },
    }

    const repeat: PromptFileAttachment = {
      ...first,
      mention: { text: "@shot.png", start: 14, end: 23 },
    }

    const other: PromptFileAttachment = {
      ...first,
      data: "BBB",
      mention: { text: "@shot-2.png", start: 28, end: 39 },
    }

    expect(deduplicateAttached([first, repeat, other])).toEqual([first, other])
  })

  test("labels attachment types from the basename extension", () => {
    expect(typeLabel("list.md", "text/plain", "File")).toBe("Markdown")
    expect(typeLabel("/repo/src/main.ts", "text/plain", "File")).toBe("TypeScript")
    expect(typeLabel("/tmp/report.pdf", "application/pdf", "File")).toBe("PDF")
    expect(typeLabel("notes.xyz", "text/plain", "File")).toBe("XYZ")
    expect(typeLabel("/home/user/my.project/Makefile", "text/plain", "File")).toBe("File")
    expect(typeLabel(".gitignore", "text/plain", "File")).toBe("File")
    expect(typeLabel("/repo/.env", "text/plain", "File")).toBe("File")
  })
})
