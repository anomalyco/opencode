import { createMarkdownCodeBlockRenderer, type MarkdownCodeBlockRenderer } from "@opentui/core"
import type { MarkdownPreprocessor, MarkdownPreprocessorInput } from "@opencode/plugin/tui/context"
import { isShallowEqual } from "remeda"
import { createMemo } from "solid-js"

export function createMarkdownRenderer(
  sources: () => ReadonlyArray<Readonly<Record<string, MarkdownCodeBlockRenderer>>>,
) {
  // Changing renderBlock makes OpenTUI destroy and rebuild every Markdown block.
  // Only invalidate it when the effective last-wins language handlers change.
  const renderers = createMemo(
    () => Object.fromEntries(sources().flatMap((source) => Object.entries(source))),
    undefined,
    { equals: isShallowEqual },
  )
  return createMemo(() =>
    Object.keys(renderers()).length === 0 ? undefined : createMarkdownCodeBlockRenderer(renderers()),
  )
}

export interface MarkdownPreprocessorSource {
  /** The plugin the preprocessor belongs to, so a failure can name it. */
  readonly id: string
  readonly preprocess: MarkdownPreprocessor
}

export function createMarkdownPreprocessor(
  sources: () => ReadonlyArray<ReadonlyArray<MarkdownPreprocessorSource>>,
  onError?: (id: string, error: unknown) => void,
) {
  const preprocessors = createMemo(() => sources().flat())
  // A render covers every streaming chunk, so report a broken preprocessor once instead of on each frame.
  const reported = new WeakSet<MarkdownPreprocessor>()
  return (text: string, input: MarkdownPreprocessorInput): string => {
    let current = text
    for (const { id, preprocess } of preprocessors()) {
      try {
        const next = preprocess(current, input)
        if (typeof next === "string") current = next
      } catch (error) {
        // Keep TUI rendering resilient: a throwing preprocessor loses its own output, not the message.
        if (reported.has(preprocess)) continue
        reported.add(preprocess)
        onError?.(id, error)
      }
    }
    return current
  }
}

/**
 * Preprocessors are display-only transforms for rendered Markdown. Source mode
 * exists to show the text the model wrote, so it must keep the raw text.
 */
export function preprocessMarkdownForMode(
  mode: "source" | "rendered",
  text: string,
  input: MarkdownPreprocessorInput,
  preprocess: (text: string, input: MarkdownPreprocessorInput) => string,
): string {
  return mode === "rendered" ? preprocess(text, input) : text
}
