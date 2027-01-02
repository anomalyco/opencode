import { afterEach, expect, test } from "bun:test"
import { mkdir, writeFile } from "node:fs/promises"
import path from "node:path"
import { discoverEditorConnection, normalizePromptContent, openEditor } from "../src/editor"
import { tmpdir } from "./fixture/fixture"

const editor = process.env.EDITOR
const visual = process.env.VISUAL
const claudeCode = process.env.OPENCODE_DISABLE_CLAUDE_CODE

afterEach(() => {
  process.env.EDITOR = editor
  process.env.VISUAL = visual
  if (claudeCode === undefined) delete process.env.OPENCODE_DISABLE_CLAUDE_CODE
  else process.env.OPENCODE_DISABLE_CLAUDE_CODE = claudeCode
})

function renderer(events: string[] = []) {
  return {
    async suspend() {
      events.push("suspend")
    },
    async resume() {
      events.push("resume")
    },
  }
}

test("rejects when the external editor cannot start", async () => {
  delete process.env.VISUAL
  process.env.EDITOR = "opencode-editor-that-does-not-exist"

  await expect(openEditor({ value: "original", renderer: renderer() as never })).rejects.toThrow()
})

test.skipIf(process.platform === "win32")("returns the edited prompt and resumes the renderer", async () => {
  await using tmp = await tmpdir()
  const script = path.join(tmp.path, "editor.sh")
  await writeFile(script, '#!/bin/sh\nprintf edited >> "$1"\n', { mode: 0o755 })
  delete process.env.VISUAL
  process.env.EDITOR = script
  const events: string[] = []

  expect(await openEditor({ value: "original ", renderer: renderer(events) as never })).toBe("original edited")
  expect(events).toEqual(["suspend", "resume"])
})

test("says which variable to set when no external editor is configured", async () => {
  delete process.env.VISUAL
  delete process.env.EDITOR
  let suspended = false
  const renderer = {
    suspend() {
      suspended = true
    },
    resume() {},
    requestRender() {},
    currentRenderBuffer: { clear() {} },
  }

  await expect(openEditor({ value: "original", renderer: renderer as never })).rejects.toThrow("$EDITOR")
  expect(suspended).toBe(false)
})

test("skips Claude IDE discovery when OPENCODE_DISABLE_CLAUDE_CODE is set", async () => {
  await using tmp = await tmpdir()
  const directory = path.join(tmp.path, "project")
  await mkdir(path.join(tmp.path, ".claude", "ide"), { recursive: true })
  await writeFile(
    path.join(tmp.path, ".claude", "ide", "1234.lock"),
    JSON.stringify({ workspaceFolders: [directory] }),
  )
  delete process.env.OPENCODE_DISABLE_CLAUDE_CODE

  expect(discoverEditorConnection(directory, tmp.path)?.url).toBe("ws://127.0.0.1:1234")

  process.env.OPENCODE_DISABLE_CLAUDE_CODE = "1"
  expect(discoverEditorConnection(directory, tmp.path)).toBeUndefined()

  process.env.OPENCODE_DISABLE_CLAUDE_CODE = "false"
  expect(discoverEditorConnection(directory, tmp.path)?.url).toBe("ws://127.0.0.1:1234")
})

test("normalizes a single trailing editor newline for one-line prompts", () => {
  expect(normalizePromptContent("hello\n")).toBe("hello")
  expect(normalizePromptContent("hello\r\n")).toBe("hello")
})

test("preserves multiline prompts that end with a newline", () => {
  expect(normalizePromptContent("hello\nworld\n")).toBe("hello\nworld\n")
})
