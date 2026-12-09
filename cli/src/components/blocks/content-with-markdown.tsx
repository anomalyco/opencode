import { memo, useEffect, useReducer, useRef } from 'react'

import {
  createStreamingMarkdownCache,
  renderMarkdown,
  renderStreamingMarkdownIncremental,
  streamingMarkdownParseDue,
  hasMarkdown,
  type MarkdownPalette,
  type StreamingMarkdownCache,
} from '../../utils/markdown-renderer'

interface ContentWithMarkdownProps {
  content: string
  isStreaming: boolean
  codeBlockWidth: number
  palette: MarkdownPalette
}

export const ContentWithMarkdown = memo(
  ({
    content,
    isStreaming,
    codeBlockWidth,
    palette,
  }: ContentWithMarkdownProps) => {
    const streamCache = useRef<StreamingMarkdownCache | null>(null)
    const [, reparse] = useReducer((n: number) => n + 1, 0)
    let parseDue: number | null = null
    let rendered: ReturnType<typeof renderMarkdown>
    if (!hasMarkdown(content)) {
      rendered = content
    } else if (isStreaming) {
      streamCache.current ??= createStreamingMarkdownCache()
      rendered = renderStreamingMarkdownIncremental(
        content,
        { codeBlockWidth, palette },
        streamCache.current,
      )
      parseDue = streamingMarkdownParseDue(content, streamCache.current)
    } else {
      streamCache.current = null
      rendered = renderMarkdown(content, { codeBlockWidth, palette })
    }

    // Text that arrived between parses shows plain until the next one; if no
    // more text comes to trigger it, run it on a timer.
    useEffect(() => {
      if (parseDue === null) return
      const timer = setTimeout(reparse, parseDue)
      return () => clearTimeout(timer)
    })

    return rendered
  },
)
