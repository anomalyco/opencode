import { describe, expect, test } from "bun:test"
import {
  appendRevertedPrompt,
  registerComposer,
  saveDraft,
  takeBackRevertedPrompts,
  takeDraft,
} from "../../src/component/prompt/draft-stash"
import { emptyPrompt } from "../../src/prompt/history"

// The Prompt component stashes an unsent draft in onCleanup and takes it back
// in onMount across route remounts, keyed by sessionID or undefined for home.

function draft(text: string, cursor = text.length) {
  return { prompt: { ...emptyPrompt(), text }, cursor }
}

describe("prompt draft stash", () => {
  test("tab-keyed drafts stay on the tab they were written in", () => {
    const two = draft("notes for session two")
    saveDraft("ses_two", two)

    // Switching to another tab or home finds nothing.
    expect(takeDraft("ses_one")).toBeUndefined()
    expect(takeDraft("home")).toBeUndefined()

    // Returning to the original tab restores exactly its draft, once.
    expect(takeDraft("ses_two")).toBe(two)
    expect(takeDraft("ses_two")).toBeUndefined()
  })

  test("each tab keeps its own draft, including home", () => {
    const one = draft("DRAFT-ONE")
    const home = draft("draft on home")
    saveDraft("ses_one", one)
    saveDraft(undefined, home)

    expect(takeDraft(undefined)).toBe(home)
    expect(takeDraft("ses_one")).toBe(one)
  })

  test("a newer draft for the same slot replaces the older one", () => {
    saveDraft("ses_a", draft("first"))
    const second = draft("second")
    saveDraft("ses_a", second)
    expect(takeDraft("ses_a")).toBe(second)
  })
})

describe("reverted prompts", () => {
  const composer = (text: string) => {
    const ref = {
      focused: true,
      current: { ...emptyPrompt(), text },
      mode: "normal" as const,
      setMode: () => {},
      set: (prompt: ReturnType<typeof emptyPrompt>) => {
        ref.current = prompt
      },
      reset: () => {},
      blur: () => {},
      focus: () => {},
      submit: () => {},
    }
    return ref
  }

  test("a redo takes back the prompt an undo restored and keeps what was typed after it", () => {
    const ref = composer("")
    const unregister = registerComposer("ses_redo", ref)
    appendRevertedPrompt("ses_redo", { ...emptyPrompt(), text: "alpha" }, "wcwidth")
    expect(ref.current.text).toBe("alpha")
    ref.set({ ...ref.current, text: ref.current.text + "bravo" })
    takeBackRevertedPrompts("ses_redo", "wcwidth")
    expect(ref.current.text).toBe("bravo")
    unregister()
  })

  test("a redo keeps text typed before the undo and leaves an edited prompt alone", () => {
    const ref = composer("draft")
    const unregister = registerComposer("ses_redo_kept", ref)
    appendRevertedPrompt("ses_redo_kept", { ...emptyPrompt(), text: "alpha" }, "wcwidth")
    expect(ref.current.text).toBe("draft\n\nalpha")
    takeBackRevertedPrompts("ses_redo_kept", "wcwidth")
    expect(ref.current.text).toBe("draft")

    appendRevertedPrompt("ses_redo_kept", { ...emptyPrompt(), text: "alpha" }, "wcwidth")
    ref.set({ ...ref.current, text: "draft\n\nalpine" })
    takeBackRevertedPrompts("ses_redo_kept", "wcwidth")
    expect(ref.current.text).toBe("draft\n\nalpine")
    unregister()
  })
})
