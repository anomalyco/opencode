import type { InlineMathRenderer } from "@opencode/plugin/tui/context"
import type { MarkdownInlineHook, MarkdownRenderable } from "@opentui/core"
import { createEffect, on, untrack } from "solid-js"
import { useInlineMathRenderer } from "../plugin/context"

// Every block that can hold inline math holds one of these.
const MATH_FILTER = ["$", "\\("]

/**
 * Returns a `<markdown>` ref, applied after `useSessionLinks()` and before `useFindHighlight()`, that turns on
 * Markdown math while a plugin renders inline math: `$…$` and `\(…\)` draw through the plugin's inline renderer,
 * and `$$…$$` and `\[…\]` reach its `math` code-block renderer. Without one, math stays text.
 */
export function useInlineMath() {
  return createInlineMath(useInlineMathRenderer())
}

/** `useInlineMath()` with the renderer it draws through. */
export function createInlineMath(renderer: () => InlineMathRenderer | undefined) {
  let markdown: MarkdownRenderable | undefined

  const math: MarkdownInlineHook = (spans, context) => {
    const render = untrack(renderer)
    // With markers shown, math keeps its source and delimiters.
    if (!render || !context.conceal) return spans
    // Math spans come in source order, so each one's typed form is searched for after the previous one.
    let from = 0
    return spans.map((span) => {
      if (span.math === undefined) return span
      const typed = typedMath(context.source, span.math, from)
      from = typed?.end ?? from
      return { ...span, text: render(span.math) || typed?.text || span.text }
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

/**
 * OpenTUI's math spans hold the TeX without its delimiters, so TeX that does not render takes them back from the
 * block's source: the first `$…$` or `\(…\)` around it at or after `from`.
 */
function typedMath(source: string, tex: string, from: number) {
  return [`$${tex}$`, `\\(${tex}\\)`]
    .map((text) => ({ text, start: source.indexOf(text, from) }))
    .filter((match) => match.start >= 0)
    .toSorted((a, b) => a.start - b.start)
    .map((match) => ({ text: match.text, end: match.start + match.text.length }))[0]
}
