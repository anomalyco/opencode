/** @jsxImportSource @opentui/solid */
import type { OpenCodeEvent, SessionInfo, SessionMessageInfo } from "@opencode/client"
import { InputRenderable, TextareaRenderable } from "@opentui/core"
import { testRender } from "@opentui/solid"
import { expect, test } from "bun:test"
import { mkdir } from "node:fs/promises"
import path from "node:path"
import { onMount, Show } from "solid-js"
import { CommandPaletteDialog } from "../../../src/component/command-palette"
import { DialogSessionRename } from "../../../src/component/dialog-session-rename"
import { DataProvider, useData, type FormWithLocation } from "../../../src/context/data"
import { ClientProvider } from "../../../src/context/client"
import { ThemeProvider } from "../../../src/context/theme"
import { Keymap } from "../../../src/context/keymap"
import { ConfigProvider } from "../../../src/config"
import { DialogProvider, useDialog, type DialogContext } from "../../../src/ui/dialog"
import { ToastProvider } from "../../../src/ui/toast"
import { createAppFixture } from "../../fixture/app"
import { emptyThemeSource, tmpdir } from "../../fixture/fixture"
import { waitForHighlightedFrame } from "../../fixture/frame"
import { TestTuiContexts } from "../../fixture/tui-environment"
import { createTuiResolvedConfig } from "../../fixture/tui-runtime"
import { createApi, createEventStream, createFetch, directory, json } from "../../fixture/tui-client"

async function mountForm(
  root: string,
  width = 80,
  fields?: FormWithLocation["fields"],
  height = 20,
  clipboardText?: string,
  response?: { reply?: 404 | 409; cancel?: 404 | 409; syncFailure?: boolean },
  metadata?: FormWithLocation["metadata"],
) {
  const state = path.join(root, "state")
  await mkdir(state, { recursive: true })

  const replies: unknown[] = []
  const cancellations: unknown[] = []
  const copied: string[] = []
  let terminal = false
  let formLists = 0
  const events = createEventStream()
  const config = createTuiResolvedConfig()
  const form = {
    id: "frm_test",
    sessionID: "ses_test",
    title: "Authorization required",
    metadata,
    fields: fields ?? [
      {
        key: "authorization",
        type: "external",
        url: "https://example.com/authorize",
        title: "Authorize access",
      },
    ],
  } satisfies FormWithLocation
  const failure = (status: 404 | 409) => {
    terminal = true
    return json(
      {
        _tag: status === 404 ? "FormNotFoundError" : "FormAlreadySettledError",
        id: form.id,
        message: status === 404 ? `Form not found: ${form.id}` : `Form already settled: ${form.id}`,
      },
      { status },
    )
  }
  const transport = createFetch((url, request) => {
    if (url.pathname === "/api/session/ses_test/form" && request.method === "GET")
      return response?.syncFailure && formLists++ > 0
        ? json({ message: "Could not refresh forms" }, { status: 500 })
        : json({ data: terminal ? [] : [form] })
    if (url.pathname === "/api/session/ses_test/form/frm_test/reply")
      return request.json().then((answer) => {
        replies.push(answer)
        return response?.reply ? failure(response.reply) : new Response(null, { status: 204 })
      })
    if (url.pathname === "/api/session/ses_test/form/frm_test" && request.method === "DELETE") {
      cancellations.push(url.searchParams.get("message") ?? true)
      return response?.cancel ? failure(response.cancel) : new Response(null, { status: 204 })
    }
  }, events)
  const { FormPrompt } = await import("../../../src/routes/session/form")

  function CurrentForm() {
    const data = useData()
    onMount(() => void data.session.form.sync(form.sessionID))
    return (
      <Show when={data.session.form.list(form.sessionID)?.[0]} keyed fallback={<text>Composer ready</text>}>
        {(current) => <FormPrompt form={current} />}
      </Show>
    )
  }

  function Harness() {
    return (
      <TestTuiContexts
        directory={root}
        paths={{
          home: root,
          state,
          worktree: root,
        }}
        clipboard={{
          async read() {
            return clipboardText === undefined ? undefined : { data: clipboardText, mime: "text/plain" }
          },
          write(text) {
            copied.push(text)
            return Promise.resolve()
          },
        }}
      >
        <ConfigProvider config={config}>
          <Keymap.Provider>
            <ClientProvider api={createApi(transport.fetch)}>
              <DataProvider directory={process.cwd()}>
                <ThemeProvider mode="dark" source={emptyThemeSource}>
                  <ToastProvider>
                    <DialogProvider>{response ? <CurrentForm /> : <FormPrompt form={form} />}</DialogProvider>
                  </ToastProvider>
                </ThemeProvider>
              </DataProvider>
            </ClientProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    )
  }

  const app = await testRender(() => <Harness />, { width, height, kittyKeyboard: true, targetFps: 240, maxFps: 1000 })
  app.renderer.start()
  await app.waitForFrame((frame) => frame.includes("Authorization required"))
  return { app, cancellations, copied, replies }
}

function mountRecoveringForm(root: string, response: { reply?: 404 | 409; cancel?: 404 | 409; syncFailure?: boolean }) {
  return mountForm(
    root,
    80,
    [{ key: "target", type: "string", options: [{ value: "staging", label: "Staging" }] }],
    20,
    undefined,
    response,
  )
}

test("restores the composer when terminal-form revalidation fails", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountRecoveringForm(tmp.path, { reply: 404, syncFailure: true })
  try {
    prompt.app.mockInput.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("Composer ready"))

    expect(prompt.replies).toHaveLength(1)
  } finally {
    prompt.app.renderer.destroy()
  }
})

for (const status of [404] as const) {
  test(`restores the composer after a terminal ${status} reply`, async () => {
    await using tmp = await tmpdir()
    const prompt = await mountRecoveringForm(tmp.path, { reply: status })
    try {
      prompt.app.mockInput.pressEnter()
      await prompt.app.waitForFrame((frame) => frame.includes("Composer ready"))

      expect(prompt.replies).toHaveLength(1)
      expect(prompt.app.captureCharFrame()).not.toContain("Form not found")
      expect(prompt.app.captureCharFrame()).not.toContain("Form already settled")
    } finally {
      prompt.app.renderer.destroy()
    }
  })

  test(`restores the composer after a terminal ${status} cancellation`, async () => {
    await using tmp = await tmpdir()
    const prompt = await mountRecoveringForm(tmp.path, { cancel: status })
    try {
      prompt.app.mockInput.pressEscape()
      await prompt.app.waitForFrame((frame) => frame.includes("Composer ready"))

      expect(prompt.cancellations).toHaveLength(1)
      expect(prompt.app.captureCharFrame()).not.toContain("Form not found")
      expect(prompt.app.captureCharFrame()).not.toContain("Form already settled")
    } finally {
      prompt.app.renderer.destroy()
    }
  })
}

test("requires explicit acknowledgement before submitting an external field", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path)
  try {
    prompt.app.mockInput.pressKey("right")
    await prompt.app.waitForFrame((frame) => frame.includes("(acknowledgement required)"))
    prompt.app.mockInput.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("External action must be acknowledged"))
    expect(prompt.replies).toEqual([])

    prompt.app.mockInput.pressKey("left")
    prompt.app.mockInput.pressKey("c")
    await prompt.app.waitForFrame((frame) => frame.includes("press enter to confirm"))
    expect(prompt.copied).toEqual(["https://example.com/authorize"])
    expect(prompt.replies).toEqual([])

    prompt.app.mockInput.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("Acknowledged"))
    expect(prompt.replies).toEqual([])

    prompt.app.mockInput.pressEnter()
    await prompt.app.waitFor(() => prompt.replies.length === 1)
    expect(prompt.replies).toEqual([{ answer: { authorization: true } }])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("includes external acknowledgements in progress", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 32)
  try {
    expect(prompt.app.captureCharFrame()).toContain("0/1")
    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("shows a compact confirmation summary", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "targets",
      type: "multiselect",
      options: [{ value: "staging", label: "Staging" }],
      default: ["staging"],
    },
  ])
  try {
    prompt.app.mockInput.pressArrow("right")
    await prompt.app.waitForFrame((frame) => frame.includes("enter submit"))

    const frame = prompt.app.captureCharFrame()
    expect(frame).not.toContain("Review")
    expect(frame).not.toContain("Submit answers")

    prompt.app.mockInput.pressEnter()
    await prompt.app.waitFor(() => prompt.replies.length === 1)
    expect(prompt.replies).toEqual([{ answer: { targets: ["staging"] } }])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("confirmation fits wrapped answers before offering scroll", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(
    tmp.path,
    48,
    [
      {
        key: "targets",
        title: "Include",
        type: "multiselect",
        options: [
          {
            value: "a very long selected deliverable that wraps",
            label: "A very long selected deliverable that wraps",
          },
        ],
        default: ["a very long selected deliverable that wraps"],
      },
      {
        key: "priority",
        title: "Priority",
        type: "multiselect",
        options: [{ value: "now", label: "Now" }],
        default: ["now"],
      },
    ],
    40,
  )
  try {
    expect(prompt.app.captureCharFrame()).toContain("Include  Priority  Submit")
    prompt.app.mockInput.pressArrow("right")
    prompt.app.mockInput.pressArrow("right")
    await prompt.app.waitForFrame((frame) => frame.includes("Priority: Now") && frame.includes("enter submit"))

    const frame = prompt.app.captureCharFrame()
    expect(frame).not.toContain("↑↓ scroll")
    const lines = frame.split("\n")
    expect(lines.findIndex((line) => line.includes("enter submit"))).toBeLessThan(20)
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("pasting on a custom choice opens its editor without submitting", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "target",
      type: "string",
      options: [{ value: "staging", label: "Staging" }],
      custom: true,
    },
  ])
  try {
    await prompt.app.mockInput.pasteBracketedText("production\nwest")
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.plainText === "production\nwest")

    await prompt.app.waitForFrame((frame) => frame.includes("production"))
    expect(prompt.app.captureCharFrame()).not.toContain("Type your own answer")
    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("pasting in an active custom editor inserts at the cursor", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "target",
      type: "string",
      options: [{ value: "staging", label: "Staging" }],
      custom: true,
    },
  ])
  try {
    prompt.app.mockInput.pressArrow("down")
    prompt.app.mockInput.pressEnter()
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor !== null)
    await prompt.app.mockInput.typeText("prodwest")
    const editor = prompt.app.renderer.currentFocusedEditor
    if (editor) editor.cursorOffset = 4

    await prompt.app.mockInput.pasteBracketedText("uction ")
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.plainText === "production west")
    await prompt.app.mockInput.typeText("!")

    expect(prompt.app.renderer.currentFocusedEditor?.plainText).toBe("production !west")
    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("clipboard shortcut opens a custom choice editor without submitting", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(
    tmp.path,
    80,
    [
      {
        key: "target",
        type: "string",
        options: [{ value: "staging", label: "Staging" }],
        custom: true,
      },
    ],
    20,
    "production\nwest",
  )
  try {
    prompt.app.mockInput.pressKey("v", { ctrl: true })
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.plainText === "production\nwest")

    await prompt.app.waitForFrame((frame) => frame.includes("production"))
    expect(prompt.app.captureCharFrame()).not.toContain("Type your own answer")
    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("typing a custom multiselect answer selects it before commit", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "targets",
      type: "multiselect",
      options: [{ value: "staging", label: "Staging" }],
      custom: true,
      minItems: 1,
    },
  ])
  try {
    prompt.app.mockInput.pressArrow("down")
    prompt.app.mockInput.pressEnter()
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor !== null)
    await prompt.app.mockInput.typeText("production")
    await prompt.app.waitForFrame((frame) => frame.includes("[✓] production"))

    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("up leaves a custom editor only from its first visual line", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "targets",
      type: "multiselect",
      options: [{ value: "staging", label: "Staging" }],
      custom: true,
    },
  ])
  try {
    prompt.app.mockInput.pressArrow("down")
    prompt.app.mockInput.pressEnter()
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor !== null)
    const editor = prompt.app.renderer.currentFocusedEditor
    editor?.setText("production\nwest")
    if (editor) editor.cursorOffset = editor.plainText.length
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.visualCursor.visualRow === 1)

    prompt.app.mockInput.pressArrow("up")
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.visualCursor.visualRow === 0)
    expect(prompt.app.renderer.currentFocusedEditor).not.toBeNull()

    prompt.app.mockInput.pressArrow("up")
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor === null)
    prompt.app.mockInput.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("[✓] Staging"))
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("typing on the highlighted custom option opens it without losing burst input", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "targets",
      type: "multiselect",
      options: [{ value: "staging", label: "Staging" }],
      custom: true,
    },
  ])
  try {
    prompt.app.mockInput.pressArrow("down")
    await prompt.app.mockInput.typeText("production target")
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.plainText === "production target")
    await prompt.app.waitForFrame((frame) => frame.includes("[✓] production target"))

    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("enter on an empty custom multiselect option clearly enters editing", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "targets",
      type: "multiselect",
      options: [{ value: "staging", label: "Staging" }],
      custom: true,
      minItems: 1,
    },
  ])
  try {
    prompt.app.mockInput.pressArrow("down")
    await prompt.app.waitForFrame((frame) => frame.includes("enter edit"))

    prompt.app.mockInput.pressEnter()
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor !== null)
    await prompt.app.waitForFrame((frame) => frame.includes("[✓] Type your own answer") && frame.includes("enter done"))
    expect(prompt.app.captureCharFrame()).toContain("esc close")
    expect(prompt.app.captureCharFrame()).not.toContain("↑↓ select")

    prompt.app.mockInput.pressEscape()
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor === null)
    await prompt.app.waitForFrame((frame) => frame.includes("[ ] Type your own answer"))

    prompt.app.mockInput.pressEnter()
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor !== null)
    prompt.app.mockInput.pressEnter()
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor === null)
    await prompt.app.waitForFrame((frame) => frame.includes("[ ] Type your own answer"))
    expect(prompt.app.captureCharFrame()).not.toContain("Select at least")

    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("defers multiselect validation until submission", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "targets",
      type: "multiselect",
      options: [{ value: "staging", label: "Staging" }],
      required: true,
      minItems: 1,
    },
    {
      key: "priority",
      type: "multiselect",
      options: [{ value: "now", label: "Now" }],
    },
  ])
  try {
    prompt.app.mockInput.pressEnter()
    prompt.app.mockInput.pressEnter()
    prompt.app.mockInput.pressArrow("right")
    await prompt.app.waitForFrame((frame) => frame.includes("[ ] Now"))
    expect(prompt.app.captureCharFrame()).not.toContain("Select at least")

    prompt.app.mockInput.pressArrow("right")
    prompt.app.mockInput.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("Select at least"))
    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("submits an optional empty multiselect as an omitted answer", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "targets",
      type: "multiselect",
      options: [{ value: "staging", label: "Staging" }],
      minItems: 1,
    },
    {
      key: "priority",
      type: "multiselect",
      options: [{ value: "now", label: "Now" }],
      default: ["now"],
    },
  ])
  try {
    prompt.app.mockInput.pressEnter()
    prompt.app.mockInput.pressEnter()
    prompt.app.mockInput.pressArrow("right")
    prompt.app.mockInput.pressArrow("right")
    prompt.app.mockInput.pressEnter()

    await prompt.app.waitFor(() => prompt.replies.length === 1)
    expect(prompt.replies).toEqual([{ answer: { priority: ["now"] } }])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("typing a custom single-select answer selects it without submitting", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "target",
      type: "string",
      options: [{ value: "staging", label: "Staging" }],
      custom: true,
    },
  ])
  try {
    prompt.app.mockInput.pressArrow("down")
    prompt.app.mockInput.pressEnter()
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor !== null)
    await prompt.app.mockInput.typeText("production")
    await prompt.app.waitForFrame((frame) => frame.includes("production"))

    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("committing a custom multiselect answer keeps one editable custom row", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "targets",
      type: "multiselect",
      options: [{ value: "staging", label: "Staging" }],
      custom: true,
    },
  ])
  try {
    await prompt.app.mockInput.pasteBracketedText("production")
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.plainText === "production")
    prompt.app.mockInput.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("2. [✓] production"))

    const frame = prompt.app.captureCharFrame()
    expect(frame).not.toContain("Type your own answer")
    expect(frame).not.toContain("3.")
    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("text fields retain default paste behavior", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [{ key: "notes", type: "string" }])
  try {
    await prompt.app.mockInput.pasteBracketedText("normal paste")

    expect(prompt.app.renderer.currentFocusedEditor?.plainText).toBe("normal paste")
    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("ctrl+c clears a text field before cancelling its form", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [{ key: "notes", type: "string" }])

  try {
    await prompt.app.mockInput.typeText("draft answer")
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.plainText === "draft answer")

    prompt.app.mockInput.pressKey("c", { ctrl: true })
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.plainText === "")
    expect(prompt.cancellations).toEqual([])

    prompt.app.mockInput.pressKey("c", { ctrl: true })
    await prompt.app.waitFor(() => prompt.cancellations.length === 1)
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("pasting on a choice without custom answers does not open an editor", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "target",
      type: "string",
      options: [{ value: "staging", label: "Staging" }],
    },
  ])
  try {
    await prompt.app.mockInput.pasteBracketedText("production")

    expect(prompt.app.renderer.currentFocusedEditor).toBeNull()
    expect(prompt.app.captureCharFrame()).not.toContain("production")
    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("space toggles the selected multiselect option", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "targets",
      type: "multiselect",
      options: [
        { value: "staging", label: "Staging" },
        { value: "production", label: "Production" },
      ],
    },
  ])
  try {
    prompt.app.mockInput.pressKey(" ")
    await prompt.app.waitForFrame((frame) => frame.includes("[✓] Staging"))
    expect(prompt.replies).toEqual([])

    prompt.app.mockInput.pressKey(" ")
    await prompt.app.waitForFrame((frame) => frame.includes("[ ] Staging"))
    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("keeps a visible space between a multiselect marker and wrapped label", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 58, [
    {
      key: "targets",
      type: "multiselect",
      options: [
        {
          value: "responsive verification across narrow and wide terminal layouts",
          label: "Responsive verification across narrow and wide terminal layouts",
        },
      ],
      default: ["responsive verification across narrow and wide terminal layouts"],
    },
  ])
  try {
    expect(prompt.app.captureCharFrame()).toContain("[✓] Responsive verification")
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("space activates the custom multiselect option", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "targets",
      type: "multiselect",
      options: [{ value: "staging", label: "Staging" }],
      custom: true,
    },
  ])
  try {
    prompt.app.mockInput.pressArrow("down")
    prompt.app.mockInput.pressKey(" ")

    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor !== null)
    await prompt.app.waitForFrame((frame) => frame.includes("[✓] Type your own answer"))
    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("space does not select a single-choice option", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [
    {
      key: "target",
      type: "string",
      options: [{ value: "staging", label: "Staging" }],
    },
  ])
  try {
    prompt.app.mockInput.pressKey(" ")
    expect(prompt.app.captureCharFrame()).not.toContain("Staging ✓")
    expect(prompt.replies).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

async function mountDialogForm(root: string) {
  const state = path.join(root, "state")
  await mkdir(state, { recursive: true })

  const replies: unknown[] = []
  const cancellations: unknown[] = []
  const renames: unknown[] = []
  const events = createEventStream()
  const config = createTuiResolvedConfig({ animations: false })
  let dialog!: DialogContext

  const formID = `frm_${crypto.randomUUID()}`
  const transport = createFetch((url, request) => {
    if (url.pathname === "/api/session/ses_test" && request.method === "PATCH")
      return request.json().then((body) => {
        renames.push(body)
        return new Response(null, { status: 204 })
      })
    if (url.pathname === "/api/session/ses_test/form" && request.method === "GET") return json({ data: [] })
    if (url.pathname === `/api/session/ses_test/form/${formID}/reply`)
      return request.json().then((answer) => {
        replies.push(answer)
        events.emit({
          id: "evt_form_replied",
          created: 2,
          type: "form.replied",
          location: { directory },
          data: { id: formID, sessionID: "ses_test", answer: answer.answer },
        })
        return new Response(null, { status: 204 })
      })
    if (url.pathname === `/api/session/ses_test/form/${formID}` && request.method === "DELETE") {
      cancellations.push(true)
      events.emit({
        id: "evt_form_cancelled",
        created: 2,
        type: "form.cancelled",
        location: { directory },
        data: { id: formID, sessionID: "ses_test" },
      })
      return new Response(null, { status: 204 })
    }
  }, events)
  const { FormPrompt } = await import("../../../src/routes/session/form")

  function Scene() {
    const data = useData()
    dialog = useDialog()
    onMount(() => void data.session.form.sync("ses_test"))
    return (
      <box height="100%" justifyContent="flex-end">
        <Show when={data.session.form.list("ses_test")?.[0]} keyed fallback={<text>Composer ready</text>}>
          {(current) => <FormPrompt form={current} />}
        </Show>
      </box>
    )
  }

  const app = await testRender(
    () => (
      <TestTuiContexts directory={directory} paths={{ home: root, state, worktree: directory }}>
        <ConfigProvider config={config}>
          <Keymap.Provider>
            <ClientProvider api={createApi(transport.fetch)}>
              <DataProvider directory={directory}>
                <ThemeProvider mode="dark" source={emptyThemeSource}>
                  <ToastProvider>
                    <DialogProvider>
                      <Scene />
                    </DialogProvider>
                  </ToastProvider>
                </ThemeProvider>
              </DataProvider>
            </ClientProvider>
          </Keymap.Provider>
        </ConfigProvider>
      </TestTuiContexts>
    ),
    { width: 80, height: 30, kittyKeyboard: true, targetFps: 240, maxFps: 1000 },
  )
  app.renderer.start()
  await app.waitForFrame((frame) => frame.includes("Composer ready"))

  const ask = (fields: Extract<OpenCodeEvent, { type: "form.created" }>["data"]["form"]["fields"]) =>
    events.emit({
      id: "evt_form_created",
      created: 1,
      type: "form.created",
      location: { directory },
      data: {
        form: {
          id: formID,
          sessionID: "ses_test",
          title: "Question",
          fields,
        },
      },
    })

  return { app, ask, cancellations, dialog: () => dialog, renames, replies }
}

test("arriving choice question keeps focus with an open rename dialog until it closes", async () => {
  await using tmp = await tmpdir()
  const scene = await mountDialogForm(tmp.path)
  try {
    DialogSessionRename.show(scene.dialog(), "ses_test", "Initial")
    await scene.app.waitForFrame(
      (frame) =>
        frame.includes("Rename session") && scene.app.renderer.currentFocusedRenderable instanceof TextareaRenderable,
    )

    scene.ask([
      {
        key: "approach",
        type: "string",
        description: "Which approach should I take?",
        options: [
          { value: "a", label: "Option A" },
          { value: "b", label: "Option B" },
        ],
        custom: true,
      },
    ])
    await scene.app.waitForFrame((frame) => frame.includes("Option A"))

    await scene.app.mockInput.typeText(" 2")
    scene.app.mockInput.pressArrow("down")
    scene.app.mockInput.pressEnter()
    await scene.app.waitForFrame((frame) => !frame.includes("Rename session"))

    expect(scene.renames).toEqual([{ title: "Initial 2" }])
    expect(scene.replies).toEqual([])
    expect(scene.cancellations).toEqual([])

    scene.app.mockInput.pressKey("2")
    await scene.app.waitFor(() => scene.replies.length === 1)
    expect(scene.replies).toEqual([{ answer: { approach: "b" } }])
  } finally {
    scene.app.renderer.destroy()
  }
})

test("arriving text question does not steal editor focus from an open rename dialog", async () => {
  await using tmp = await tmpdir()
  const scene = await mountDialogForm(tmp.path)
  try {
    DialogSessionRename.show(scene.dialog(), "ses_test", "Draft")
    await scene.app.waitForFrame(
      (frame) =>
        frame.includes("Rename session") && scene.app.renderer.currentFocusedRenderable instanceof TextareaRenderable,
    )

    scene.ask([{ key: "notes", type: "string", description: "Explain why" }])
    await scene.app.waitForFrame((frame) => frame.includes("Explain why"))

    await scene.app.mockInput.typeText(" title")
    scene.app.mockInput.pressEnter()
    await scene.app.waitForFrame(
      (frame) =>
        !frame.includes("Rename session") && scene.app.renderer.currentFocusedRenderable instanceof TextareaRenderable,
    )

    expect(scene.renames).toEqual([{ title: "Draft title" }])
    expect(scene.replies).toEqual([])

    await scene.app.mockInput.typeText("because")
    scene.app.mockInput.pressEnter()
    scene.app.mockInput.pressEnter()
    await scene.app.waitFor(() => scene.replies.length === 1)
    expect(scene.replies).toEqual([{ answer: { notes: "because" } }])
  } finally {
    scene.app.renderer.destroy()
  }
})

test("escape closes an open command palette instead of cancelling an arriving question", async () => {
  await using tmp = await tmpdir()
  const scene = await mountDialogForm(tmp.path)
  try {
    scene.dialog().replace(() => <CommandPaletteDialog />)
    await scene.app.waitForFrame(
      (frame) => frame.includes("Commands") && scene.app.renderer.currentFocusedRenderable instanceof InputRenderable,
    )

    scene.ask([
      {
        key: "approach",
        type: "string",
        options: [
          { value: "a", label: "Option A" },
          { value: "b", label: "Option B" },
        ],
      },
    ])
    await scene.app.waitForFrame((frame) => frame.includes("Option A"))

    scene.app.mockInput.pressEscape()
    await scene.app.waitForFrame((frame) => !frame.includes("Commands"))
    expect(scene.cancellations).toEqual([])
    expect(scene.app.captureCharFrame()).toContain("Option A")

    scene.app.mockInput.pressEnter()
    await scene.app.waitFor(() => scene.replies.length === 1)
    expect(scene.replies).toEqual([{ answer: { approach: "a" } }])
  } finally {
    scene.app.renderer.destroy()
  }
})

const issues: Extract<FormWithLocation["fields"][number], { type: "table" }> = {
  key: "issues",
  type: "table",
  title: "Issues",
  required: true,
  removable: true,
  columns: [
    { key: "number", type: "integer", title: "Issue", readOnly: true },
    { key: "title", type: "string", title: "Title", readOnly: true },
    { key: "reason", type: "string", title: "Reason", required: true, minLength: 3 },
    { key: "weight", type: "integer", title: "Weight", maximum: 5 },
  ],
  rows: [
    { id: "a", cells: { number: 41, title: "Login does nothing", reason: "stale", weight: 1 } },
    { id: "b", cells: { number: 57, title: "Crash on empty config", reason: "done" } },
  ],
}

function mountProposal(root: string, fields: FormWithLocation["fields"], width = 80, height = 30) {
  return mountForm(root, width, fields, height, undefined, undefined, {
    kind: "propose",
    message: "Also allows: shell gh issue close *",
  })
}

test.each([80, 140])("a proposal shows every value and is approved with one key at %d columns", async (width) => {
  await using tmp = await tmpdir()
  const prompt = await mountProposal(
    tmp.path,
    [
      { key: "repository", type: "string", title: "Repository", readOnly: true, default: "example/tracker" },
      { key: "draft", type: "boolean", title: "Draft", default: true },
      issues,
    ],
    width,
  )
  try {
    const lines = prompt.app.captureCharFrame().split("\n")
    expect(lines.join("\n")).toContain("Also allows: shell gh issue close *")
    expect(lines.join("\n")).toContain("Repository: example/tracker")
    expect(lines.join("\n")).toContain("Approve   Send back   Reject")
    const header = lines.find((line) => line.includes("Issue ") && line.includes("Reason"))!
    const rows = ["Login does nothing", "Crash on empty config"].map(
      (text) => lines.find((line) => line.includes(text))!,
    )
    expect(rows[0]!.indexOf("Login")).toBe(header.indexOf("Title"))
    expect(rows[1]!.indexOf("Crash")).toBe(header.indexOf("Title"))
    expect(rows[0]!.indexOf("stale")).toBe(header.indexOf("Reason"))
    expect(rows[1]!.indexOf("done")).toBe(header.indexOf("Reason"))

    prompt.app.mockInput.pressEnter()
    await prompt.app.waitFor(() => prompt.replies.length === 1)
    expect(prompt.replies).toEqual([{ answer: { draft: true, issues: issues.rows } }])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test.each([80, 140])("a table's rows are removed and their cells edited in place at %d columns", async (width) => {
  await using tmp = await tmpdir()
  const prompt = await mountProposal(tmp.path, [issues], width)
  const input = prompt.app.mockInput
  const editor = (text: string) =>
    prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.plainText === text)
  try {
    input.pressArrow("up")
    await prompt.app.waitForFrame((frame) => frame.includes("› [✓] 57"))
    input.pressEnter()
    await editor("done")
    // Each column checks its own value.
    input.pressBackspace()
    input.pressBackspace()
    input.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("Must be at least 3 characters"))
    await input.typeText("ne")
    input.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("Weight:"))
    await editor("")
    await input.typeText("9")
    input.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("Must be at most 5"))
    input.pressBackspace()
    await input.typeText("4")
    input.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("(not set) → 4") && frame.includes("1 edited"))

    input.pressArrow("up")
    input.pressKey(" ")
    await prompt.app.waitForFrame((frame) => frame.includes("› [ ] 41") && frame.includes("1 of 2 rows kept"))
    expect(prompt.app.captureCharFrame()).toContain("2 edited")
    input.pressKey("\t")
    input.pressEnter()
    await prompt.app.waitFor(() => prompt.replies.length === 1)
    expect(prompt.replies).toEqual([
      {
        answer: {
          issues: [{ id: "b", cells: { number: 57, title: "Crash on empty config", reason: "done", weight: 4 } }],
        },
      },
    ])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("escape in a row drops all of its open edits, and a required table keeps a row", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountProposal(tmp.path, [issues])
  const input = prompt.app.mockInput
  try {
    input.pressArrow("up")
    input.pressEnter()
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.plainText === "done")
    await input.typeText("!")
    input.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("done → done!"))
    input.pressEscape()
    await prompt.app.waitForFrame((frame) => !frame.includes("edited") && frame.includes("esc reject"))
    expect(prompt.cancellations).toEqual([])

    input.pressKey(" ")
    input.pressArrow("up")
    input.pressKey(" ")
    await prompt.app.waitForFrame((frame) => frame.includes("0 of 2 rows kept"))
    input.pressKey("\t")
    input.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("Issues: Keep at least one row"))
    expect(prompt.replies).toEqual([])
    input.pressKey("r")
    await prompt.app.waitForFrame((frame) => frame.includes("Issues: 2 rows"))
    input.pressEscape()
    await prompt.app.waitFor(() => prompt.cancellations.length === 1)
    expect(prompt.cancellations).toEqual([true])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("clicking a row that cannot change does not approve", async () => {
  await using tmp = await tmpdir()
  const locked = { ...issues, key: "locked", title: "Locked", readOnly: true }
  const fixed = {
    ...issues,
    key: "fixed",
    title: "Fixed",
    removable: false,
    columns: [{ key: "title", type: "string", title: "Title", readOnly: true }],
    rows: [{ id: "a", cells: { title: "Fixed row" } }],
  } satisfies FormWithLocation["fields"][number]
  const prompt = await mountProposal(tmp.path, [locked, fixed, { key: "draft", type: "boolean", title: "Draft" }])
  try {
    const click = async (text: string) => {
      const lines = prompt.app.captureCharFrame().split("\n")
      const y = lines.findIndex((line) => line.includes(text))
      expect(y).toBeGreaterThan(-1)
      await prompt.app.mockMouse.click(lines[y]!.indexOf(text) + 1, y)
    }
    await click("Login does nothing")
    await click("Fixed row")
    // A row that can change still answers to a click, so the ones before it were handled too.
    await click("Draft:")
    await prompt.app.waitForFrame((frame) => frame.includes("› Draft: (not set) → Yes"))
    expect(prompt.replies).toEqual([])
    expect(prompt.cancellations).toEqual([])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("read-only values are muted and not checked", async () => {
  await using tmp = await tmpdir()
  const locked: typeof issues = {
    ...issues,
    readOnly: true,
    rows: [
      { id: "a", cells: { number: 41, title: "Login does nothing", reason: "no", weight: 9 } },
      { id: "b", cells: {} },
    ],
  }
  const prompt = await mountProposal(tmp.path, [
    { key: "repository", type: "string", title: "Repository", readOnly: true, minLength: 20, default: "tracker" },
    { key: "note", type: "string", title: "Note", default: "editable text" },
    locked,
  ])
  try {
    const frame = prompt.app.captureCharFrame()
    expect(frame).toMatch(/41 +Login does nothing +no +9/)
    expect(frame).not.toContain("Must be")
    expect(frame).not.toContain("required)")
    const color = (text: string) =>
      prompt.app
        .captureSpans()
        .lines.flatMap((line) => line.spans)
        .find((span) => span.text.includes(text))!
        .fg.toInts()
    expect(color("tracker")).toEqual(color("Repository"))
    expect(color("Login does nothing")).toEqual(color("Repository"))
    expect(color("editable text")).not.toEqual(color("Repository"))

    prompt.app.mockInput.pressEnter()
    await prompt.app.waitFor(() => prompt.replies.length === 1)
    expect(prompt.replies).toEqual([{ answer: { note: "editable text" } }])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("a cell with its own value beside the options opens with it, also after a reset", async () => {
  await using tmp = await tmpdir()
  const table = {
    key: "issues",
    type: "table",
    title: "Issues",
    columns: [
      { key: "reason", type: "string", title: "Reason", options: [{ value: "stale", label: "stale" }], custom: true },
    ],
    rows: [{ id: "a", cells: { reason: "wontfix" } }],
  } satisfies FormWithLocation["fields"][number]
  const prompt = await mountProposal(tmp.path, [table])
  const input = prompt.app.mockInput
  const open = async () => {
    input.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("2. wontfix"))
    input.pressEnter()
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.plainText === "wontfix")
  }
  try {
    input.pressArrow("up")
    await open()
    input.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("› wontfix") && !frame.includes("edited"))
    await open()
    await input.typeText("!")
    input.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("wontfix → wontfix!"))
    input.pressKey("r")
    await prompt.app.waitForFrame((frame) => !frame.includes("edited"))
    await open()
    input.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("› wontfix") && !frame.includes("edited"))
    input.pressKey("\t")
    input.pressEnter()
    await prompt.app.waitFor(() => prompt.replies.length === 1)
    expect(prompt.replies).toEqual([{ answer: { issues: table.rows } }])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("n sends a proposal back with a note", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountProposal(tmp.path, [issues])
  const input = prompt.app.mockInput
  try {
    input.pressKey("n")
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.plainText === "")
    input.pressEnter()
    await prompt.app.waitForFrame((frame) => frame.includes("Write what should change"))
    input.pressEscape()
    await prompt.app.waitForFrame((frame) => frame.includes("enter approve"))
    expect(prompt.cancellations).toEqual([])
    input.pressKey("n")
    await prompt.app.waitFor(() => prompt.app.renderer.currentFocusedEditor?.plainText === "")
    await input.typeText("only close 57")
    input.pressEnter()
    await prompt.app.waitFor(() => prompt.cancellations.length === 1)
    expect(prompt.cancellations).toEqual(["only close 57"])
  } finally {
    prompt.app.renderer.destroy()
  }
})

const actions: Record<string, string | string[]>[] = [
  { tool: "shell", action: "shell", resources: ["gh issue close *", "gh issue edit *"], effect: "granted" },
  { tool: "github.add_label", action: "github_add_label", effect: "allowed" },
  { tool: "write", action: "edit", effect: "asks", note: "needs approval per call by policy" },
  { tool: "webfetch", action: "webfetch", effect: "denied" },
]

test.each([80, 140])("a proposal lists what its block may call at %d columns", async (width) => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, width, [issues], 30, undefined, undefined, {
    kind: "propose",
    actions,
    message: "Repeated as text",
    plainFallback: true,
  })
  try {
    const lines = prompt.app
      .captureCharFrame()
      .split("\n")
      .map((line) => line.replace(/^[┃\s]+/, "").trimEnd())
    const start = lines.indexOf("Approving runs this block. It may call:")
    expect(lines.slice(start + 1, start + 6)).toEqual([
      "- shell: gh issue close *, gh issue edit * · allowed by this approval",
      "- github.add_label · already allowed",
      "- write (edit) · will still ask (needs approval per call by policy)",
      "- webfetch · denied",
      "",
    ])
    expect(lines.join("\n")).not.toContain("Repeated as text")
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("a proposal shows its own message above its actions", async () => {
  await using tmp = await tmpdir()
  const prompt = await mountForm(tmp.path, 80, [issues], 30, undefined, undefined, {
    kind: "propose",
    actions,
    message: "No activity in 90 days",
  })
  try {
    const frame = prompt.app.captureCharFrame()
    expect(frame).toContain("No activity in 90 days")
    expect(frame.indexOf("No activity in 90 days")).toBeLessThan(frame.indexOf("Approving runs this block."))
  } finally {
    prompt.app.renderer.destroy()
  }
})

test("c shows a proposal's block before its tool part is loaded", async () => {
  await using tmp = await tmpdir()
  const source = "async () => {\n  await tools.shell({ command })\n}"
  const prompt = await mountForm(tmp.path, 80, [issues], 30, undefined, undefined, {
    kind: "propose",
    tool: { messageID: "msg_missing", id: "call_missing" },
    block: { source, line: 9 },
  })
  try {
    expect(prompt.app.captureCharFrame()).toContain("c block")
    prompt.app.mockInput.pressKey("c")
    await waitForHighlightedFrame(prompt.app, (frame) => /^\W*11 }/m.test(frame))
    const frame = prompt.app.captureCharFrame()
    expect(frame).toContain("Proposed block")
    expect(frame).toMatch(/^\W*9  async \(\) => \{/m)
    expect(frame).toMatch(/^\W*10   await tools\.shell\(\{ command \}\)/m)
    prompt.app.mockInput.pressKey("c")
    await prompt.app.waitForFrame((frame) => frame.includes("✓ copied"))
    expect(prompt.copied).toEqual([source])
  } finally {
    prompt.app.renderer.destroy()
  }
})

test.each([
  { shows: "the script a proposal comes from", block: undefined, hint: "c script" },
  { shows: "only the block a proposal runs", block: { source: "await tools.close(41)", line: 2 }, hint: "c block" },
])("c shows $shows", async ({ block, hint }) => {
  const session = {
    id: "ses_propose",
    title: "Proposal",
    projectID: "proj_test",
    location: { directory },
    cost: 0,
    tokens: { input: 0, output: 0, reasoning: 0, cache: { read: 0, write: 0 } },
    time: { created: 0, updated: 0 },
  } satisfies SessionInfo
  const form = {
    id: "frm_script",
    sessionID: session.id,
    title: "Run the plan",
    metadata: { kind: "propose", tool: { messageID: "msg_script", id: "call_script" }, ...(block ? { block } : {}) },
    fields: [{ key: "draft", type: "boolean", title: "Draft", default: true }],
  } satisfies FormWithLocation
  const messages: SessionMessageInfo[] = [
    {
      type: "assistant",
      id: "msg_script",
      agent: "build",
      model: { providerID: "fixture", id: "fixture" },
      time: { created: 1 },
      content: [
        { type: "text", text: "Preparing it" },
        {
          type: "tool",
          id: "call_script",
          name: "execute",
          time: { created: 1, ran: 1 },
          state: { status: "running", input: { code: "prepare()\nawait tools.close(41)\nfinish()" }, metadata: {} },
        },
      ],
    },
  ]
  await using setup = await createAppFixture({
    width: 100,
    height: 40,
    config: { animations: false, tabs: { mode: "off" } },
    args: { sessionID: session.id },
    fetch: (url) => {
      if (url.pathname === "/api/session") return json({ data: [session], cursor: {} })
      if (url.pathname === `/api/session/${session.id}`) return json({ data: session })
      if (url.pathname.endsWith("/message")) return json({ data: messages, cursor: {} })
      if (url.pathname.endsWith("/inbox")) return json({ data: [] })
      if (url.pathname === `/api/session/${session.id}/form`) return json({ data: [form] })
    },
  })
  await waitForHighlightedFrame(setup, (frame) => frame.includes("Preparing it"))
  await setup.waitForFrame((frame) => frame.includes(hint))
  setup.mockInput.pressKey("c")
  await waitForHighlightedFrame(setup, (frame) => /2 await tools\.close\(41\)/.test(frame))
  const frame = setup.captureCharFrame()
  expect(frame.includes("1 prepare()")).toBe(!block)
  expect(frame.includes("3 finish()")).toBe(!block)
  setup.mockInput.pressEscape()
  await setup.waitForFrame((frame) => !frame.includes("await tools.close(41)") && frame.includes("enter approve"))
})
