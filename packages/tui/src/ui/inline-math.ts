import type { InlineMathRenderer } from "@opencode/plugin/tui/context"
import type { MarkdownInlineHook, MarkdownRenderable } from "@opentui/core"
import { createEffect, on, untrack } from "solid-js"
import { usePlugin } from "../plugin/context"

// Every block that can hold inline math holds one of these.
const MATH_FILTER = ["$", "\\("]

/**
 * Returns a `<markdown>` ref, applied after `useSessionLinks()` and before `useFindHighlight()`, that turns on
 * Markdown math while a plugin renders inline math: `$…$` and `\(…\)` draw through the plugin's inline renderer,
 * and `$$…$$` and `\[…\]` reach its `math` code-block renderer. Without one, math stays text.
 */
export function useInlineMath() {
  return createInlineMath(usePlugin().inlineMath)
}

/** `useInlineMath()` with the renderer it draws through. */
export function createInlineMath(renderer: () => InlineMathRenderer | undefined) {
  let markdown: MarkdownRenderable | undefined

  const math: MarkdownInlineHook = (spans, context) => {
    const render = untrack(renderer)
    // With markers shown, math keeps its source and delimiters; TeX that does not parse shows as typed.
    if (!render || !context.conceal) return spans
    return spans.map((span) => {
      if (span.math === undefined) return span
      const text = render(span.math)
      return text ? { ...span, text } : span
    })
  }

  createEffect(
    on(renderer, (render) => {
      if (!markdown || markdown.isDestroyed) return
      // Changing extensions parses the document again, which runs the hook on every block.
      if (markdown.extensions.includes("math") !== Boolean(render)) markdown.extensions = render ? ["math"] : []
      else markdown.rerunInlineHook((source) => MATH_FILTER.some((marker) => source.includes(marker)))
    }),
  )

  return (renderable: MarkdownRenderable) => {
    markdown = renderable
    const previous = renderable.inlineHook
    const filter = renderable.inlineHookFilter
    renderable.extensions = renderer() ? ["math"] : []
    renderable.inlineHook = previous ? (spans, context) => previous(math(spans, context), context) : math
    // An earlier hook without a filter already sees every block.
    renderable.inlineHookFilter = previous && !filter ? undefined : [...(filter ?? []), ...MATH_FILTER]
  }
}
