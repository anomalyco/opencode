import { afterEach, expect, jest, test } from "bun:test"
import { createRoot } from "solid-js"
import { createStore, unwrap } from "solid-js/store"
import type { ComposerPersistedState, ComposerSuggestion } from "@/composer/types"
import { createComposerEditor } from "@/composer/editor/interaction"
import { composerPopoverActiveID } from "@/composer/suggestions/machine"

afterEach(() => {
  jest.useRealTimers()
})

test("moves the @ highlight to the first file once the next search reorders the results", async () => {
  const value = setup({ se: ["src/server.ts", "src/session.ts"], ses: ["src/session.ts", "src/server.ts"] })

  try {
    await value.type("@se")
    expect(activeID(value)).toBe("file:src/server.ts")
    await value.type("@ses", { search: false })
    expect(value.editor.suggestions().map((item) => item.id)).toEqual(["file:src/server.ts", "file:src/session.ts"])
    await value.search()
    expect(activeID(value)).toBe("file:src/session.ts")
  } finally {
    value.dispose()
  }
})

test("Enter does not pick a file left over from the previous @ query while the next search runs", async () => {
  const value = setup({ r: ["r/plan.md"], re: ["re/plan.md"], rez: [] })

  try {
    await value.type("@r")
    await value.type("@re")
    await value.type("@rez", { search: false })
    expect(value.editor.suggestions().map((item) => item.id)).toEqual(["file:re/plan.md"])
    value.editor.onKeyDown(new KeyboardEvent("keydown", { key: "Enter" }))
    expect(value.editor.value()).toBe("@rez")
    expect(value.editor.parts().some((part) => part.type === "file")).toBe(false)
    await value.search()
    expect(value.editor.suggestions()).toEqual([])
  } finally {
    value.dispose()
  }
})

test("a failed @ search clears the previous query's files instead of leaving them unselectable", async () => {
  const value = setup({ re: ["re/plan.md"] })

  try {
    await value.type("@re")
    await value.type("@rez", { search: false })
    expect(value.editor.suggestions().map((item) => item.id)).toEqual(["file:re/plan.md"])
    await value.search()
    expect(value.editor.suggestions()).toEqual([])
  } finally {
    value.dispose()
  }
})

test("closing @ aborts its session search, and reopening on the same word waits for a fresh one", async () => {
  const searches: { word: string; signal: AbortSignal; done: PromiseWithResolvers<void> }[] = []

  const value = setup(
    {},
    {
      requestSessionSearch: (word, signal) => {
        const done = Promise.withResolvers<void>()
        searches.push({ word, signal, done })

        return done.promise
      },
    },
  )

  try {
    await value.type("@auth", { search: false })
    searches[0]?.done.resolve()
    await flush()
    await value.type("", { search: false })
    await value.type("@auth", { search: false })
    await value.type("@auth ", { search: false })
    expect(searches.map((search) => search.word)).toEqual(["auth", "auth"])
    expect(value.editor.state.popover.type).toBe("context")

    await value.type("", { search: false })
    expect(searches[1]?.signal.aborted).toBe(true)
  } finally {
    value.dispose()
  }
})

test("moving the @ highlight reuses the current query results", async () => {
  const searches: string[] = []

  const value = setup(
    { se: ["src/server.ts", "src/session.ts"] },
    {
      searchSessions: (query) => {
        searches.push(query)

        return []
      },
    },
  )

  try {
    await value.type("@se")
    searches.length = 0
    value.editor.onKeyDown(new KeyboardEvent("keydown", { key: "ArrowDown" }))
    expect(activeID(value)).toBe("file:src/session.ts")
    expect(searches).toEqual([])
  } finally {
    value.dispose()
  }
})

test("ranks attached media first, selects it immediately on Enter, and matches spaced attachment names", async () => {
  const shot: ComposerSuggestion = {
    id: "attachment:att_1",
    kind: "attachment",
    label: "Screenshot 2026.png",
    mention: {
      type: "attachment",
      attachmentID: "att_1",
      filename: "Screenshot 2026.png",
      mime: "image/png",
      content: "@Screenshot 2026.png",
      start: 0,
      end: 0,
    },
  }

  const hero: ComposerSuggestion = {
    id: "attachment:att_2",
    kind: "attachment",
    label: "hero.png",
    mention: {
      type: "attachment",
      attachmentID: "att_2",
      filename: "hero.png",
      mime: "image/png",
      content: "@hero.png",
      start: 0,
      end: 0,
    },
  }

  const value = setup({ he: ["src/hero.png"] }, { context: () => [shot, hero] })

  try {
    await value.type("@he", { search: false })
    expect(activeID(value)).toBe("attachment:att_2")
    await value.search()
    expect(value.editor.suggestions().map((item) => item.id)).toEqual(["attachment:att_2", "file:src/hero.png"])

    await value.type("@Screenshot 2026", { search: false })
    expect(value.editor.state.popover.type).toBe("context")
    expect(value.editor.suggestions().map((item) => item.id)).toEqual(["attachment:att_1"])

    value.editor.onKeyDown(new KeyboardEvent("keydown", { key: "Enter" }))
    expect(unwrap(value.editor.parts())).toMatchObject([
      {
        type: "attachment",
        attachmentID: "att_1",
        filename: "Screenshot 2026.png",
        content: "@Screenshot 2026.png",
        start: 0,
        end: 20,
      },
      { type: "text", content: " ", start: 20, end: 21 },
    ])

    await value.type("@hero world", { search: false })
    expect(value.editor.state.popover.type).toBe("closed")
  } finally {
    value.dispose()
  }
})

test("mentionAttachment replaces an active @query, closes the popover, and ignores detached items", async () => {
  const first = { type: "path" as const, id: "att_1", filename: "shot.png", mime: "image/png", path: "/a/shot.png" }
  const second = { type: "path" as const, id: "att_2", filename: "shot.png", mime: "image/png", path: "/b/shot.png" }

  const detached = {
    type: "path" as const,
    id: "att_gone",
    filename: "gone.png",
    mime: "image/png",
    path: "/c/gone.png",
  }

  const value = setup({})

  try {
    value.editor.onInput(
      "Look at @sh",
      [{ type: "text", content: "Look at @sh", start: 0, end: 11 }, first, second],
      11,
    )
    await flush()
    expect(value.editor.state.popover.type).toBe("context")

    value.editor.mentionAttachment(detached)
    expect(value.editor.state.popover.type).toBe("context")

    value.editor.mentionAttachment(second)
    expect(value.editor.state.popover.type).toBe("closed")

    expect(unwrap(value.editor.parts())).toEqual([
      { type: "text", content: "Look at ", start: 0, end: 8 },
      {
        type: "attachment",
        attachmentID: "att_2",
        filename: "shot.png",
        mime: "image/png",
        content: "@shot-2.png",
        start: 8,
        end: 19,
      },
      { type: "text", content: " ", start: 19, end: 20 },
      first,
      second,
    ])
  } finally {
    value.dispose()
  }
})

function setup(
  results: Record<string, string[]>,
  options?: {
    context?: () => ComposerSuggestion[]
    searchSessions?: (query: string) => ComposerSuggestion[]
    requestSessionSearch?: (word: string, signal: AbortSignal) => Promise<void>
  },
) {
  jest.useFakeTimers()

  return createRoot((dispose) => {
    const store = createStore<ComposerPersistedState>({
      prompt: [{ type: "text", content: "", start: 0, end: 0 }],
      cursor: 0,
      context: { items: [] },
    })

    const editor = createComposerEditor({
      store,
      commands: () => [],
      context: () => options?.context?.() ?? [],
      searchContextFiles: (query) => {
        const paths = results[query]

        if (!paths) return Promise.reject(new Error(`No results for ${query}`))

        return paths.map(file)
      },
      searchSessions: options?.searchSessions,
      requestSessionSearch: options?.requestSessionSearch,
      view: { submit: { stopping: () => false, onSubmit() {}, onStop() {} } },
    })

    const search = async () => {
      jest.runOnlyPendingTimers()

      await flush()
    }

    const type = async (content: string, options?: { search: boolean }) => {
      editor.onInput(content, [{ type: "text", content, start: 0, end: content.length }], content.length)

      await flush()

      if (options?.search !== false) await search()
    }

    return { editor, type, search, dispose }
  })
}

// The search result and the filtered list each settle a few microtasks later.
async function flush() {
  for (const _ of Array.from({ length: 5 })) await Promise.resolve()
}

function activeID(value: ReturnType<typeof setup>) {
  return composerPopoverActiveID(value.editor.state)
}

function file(path: string): ComposerSuggestion {
  return {
    id: `file:${path}`,
    kind: "file",
    label: path,
    path,
    mention: { type: "file", path, content: `@${path}`, start: 0, end: 0 },
  }
}
