import { expect, test } from "bun:test"
import { createRoot, createSignal } from "solid-js"
import { createStore } from "solid-js/store"
import type { ComposerPersistedState } from "../types"
import { createComposerEditor, shouldHandlePasteAsAttachment } from "./interaction"

test("handles clipboard files, and native images only when the clipboard has no text", () => {
  expect(shouldHandlePasteAsAttachment(clipboard(), false)).toBe(false)
  expect(shouldHandlePasteAsAttachment(clipboard(), true)).toBe(true)
  expect(shouldHandlePasteAsAttachment(clipboard(["text/plain"]), true)).toBe(false)
  expect(shouldHandlePasteAsAttachment(clipboard([], [{ kind: "file" }]), false)).toBe(true)
})

test("pastes rich text as text even when the clipboard also carries a rendered image", () => {
  const image = [{ kind: "file" }]

  expect(shouldHandlePasteAsAttachment(clipboard(["text/plain", "text/html", "text/rtf", "Files"], image), true)).toBe(
    false,
  )
  expect(shouldHandlePasteAsAttachment(clipboard(["text/plain", "text/rtf", "Files"], image), false)).toBe(false)
  expect(shouldHandlePasteAsAttachment(clipboard(["text/html", "Files"], image), false)).toBe(true)
  expect(shouldHandlePasteAsAttachment(clipboard(["text/plain", "text/html", "Files"], image), false)).toBe(true)
  expect(shouldHandlePasteAsAttachment(clipboard(["text/plain", "Files"], image), false)).toBe(true)
})

function clipboard(types: string[] = [], items: Array<{ kind: string }> = []) {
  return { types, items }
}

test("Tab accepts a prompt suggestion into the draft without submitting, Escape dismisses, and canSubmit reflects it", () => {
  createRoot((dispose) => {
    try {
      const store = createStore<ComposerPersistedState>({
        prompt: [{ type: "text", content: "", start: 0, end: 0 }],
        cursor: 0,
        mode: "normal",
        context: { items: [] },
      })

      const [suggested, setSuggested] = createSignal<string | undefined>("Run the tests")
      const submitted: Array<{ alternate?: boolean; first?: boolean } | undefined> = []

      const model = createComposerEditor({
        store,
        commands: () => [],
        context: () => [],
        searchContextFiles: async () => [],
        view: {
          suggestion: {
            text: suggested,
            acceptLabel: () => "Accept",
            clear: () => setSuggested(undefined),
          },
          submit: {
            stopping: () => false,
            onSubmit: (options) => submitted.push(options),
            onStop: () => {},
          },
        },
      })

      expect(model.canSubmit()).toBe(true)

      const esc = new KeyboardEvent("keydown", { key: "Escape", cancelable: true })
      expect(model.onKeyDown(esc)).toBe(true)
      expect(esc.defaultPrevented).toBe(true)
      expect(suggested()).toBeUndefined()
      expect(model.canSubmit()).toBe(false)

      const noopEsc = new KeyboardEvent("keydown", { key: "Escape", cancelable: true })
      expect(model.onKeyDown(noopEsc)).toBe(false)
      expect(noopEsc.defaultPrevented).toBe(false)

      setSuggested("Add unit tests")
      expect(model.canSubmit()).toBe(true)

      const tab = new KeyboardEvent("keydown", { key: "Tab", cancelable: true })
      expect(model.onKeyDown(tab)).toBe(true)
      expect(tab.defaultPrevented).toBe(true)
      expect(suggested()).toBeUndefined()
      expect(model.value()).toBe("Add unit tests")
      expect(submitted).toEqual([])
    } finally {
      dispose()
    }
  })
})

test("open suggestion popover keeps Tab and Escape priority over prompt suggestions", () => {
  createRoot((dispose) => {
    try {
      const store = createStore<ComposerPersistedState>({
        prompt: [{ type: "text", content: "", start: 0, end: 0 }],
        cursor: 0,
        mode: "normal",
        context: { items: [] },
      })

      const [suggested, setSuggested] = createSignal<string | undefined>("Run the tests")

      const model = createComposerEditor({
        store,
        commands: () => [
          {
            id: "cmd:compact",
            kind: "command",
            label: "/compact",
            title: "Compact",
            onSelect: () => {},
          },
        ],
        context: () => [],
        searchContextFiles: async () => [],
        view: {
          suggestion: {
            text: suggested,
            acceptLabel: () => "Accept",
            clear: () => setSuggested(undefined),
          },
          submit: {
            stopping: () => false,
            onSubmit: () => {},
            onStop: () => {},
          },
        },
      })

      model.openCommands()
      expect(model.state.popover.type).toBe("command-inline")

      const tab = new KeyboardEvent("keydown", { key: "Tab", cancelable: true })
      expect(model.onKeyDown(tab)).toBe(true)
      expect(tab.defaultPrevented).toBe(true)
      expect(suggested()).toBe("Run the tests")
      expect(model.value()).toBe("/")

      const esc = new KeyboardEvent("keydown", { key: "Escape", cancelable: true })
      expect(model.onKeyDown(esc)).toBe(true)
      expect(model.state.popover.type).toBe("closed")
      expect(suggested()).toBe("Run the tests")
    } finally {
      dispose()
    }
  })
})
