import { TextAttributes } from '@opentui/core'
import React from 'react'
import remarkBreaks from 'remark-breaks'
import remarkGfm from 'remark-gfm'
import remarkParse from 'remark-parse'
import stringWidth from 'string-width'
import { unified } from 'unified'

import { logger } from './logger'

import type {
  Blockquote,
  Code,
  Content,
  Emphasis,
  Heading,
  InlineCode,
  Link,
  List,
  ListItem,
  Paragraph,
  Root,
  Strong,
  Table,
  TableCell,
  TableRow,
  Text,
} from 'mdast'
import type { ReactNode } from 'react'

// Helper component to work around TypeScript's Fragment key typing issue
const KeyedFragment = React.Fragment as React.FC<{ key?: string | number; children?: ReactNode }>

// Helper to wrap segments in KeyedFragments
const wrapSegmentsInFragments = (
  segments: ReactNode[],
  keyPrefix: string,
): ReactNode => {
  return segments.map((segment, idx) => (
    <KeyedFragment key={keyPrefix + '-' + idx}>{segment}</KeyedFragment>
  ))
}

export interface MarkdownPalette {
  inlineCodeFg: string
  codeBackground: string
  codeHeaderFg: string
  headingFg: Record<number, string>
  listBulletFg: string
  blockquoteBorderFg: string
  blockquoteTextFg: string
  dividerFg: string
  codeTextFg: string
  codeMonochrome: boolean
  linkFg: string
}

export interface MarkdownRenderOptions {
  palette?: Partial<MarkdownPalette>
  codeBlockWidth?: number
}

const defaultPalette: MarkdownPalette = {
  inlineCodeFg: '#86efac',
  codeBackground: '#0d1117',
  codeHeaderFg: '#666',
  headingFg: {
    1: 'magenta',
    2: 'green',
    3: 'green',
    4: 'green',
    5: 'green',
    6: 'green',
  },
  listBulletFg: 'white',
  blockquoteBorderFg: 'gray',
  blockquoteTextFg: 'gray',
  dividerFg: '#666',
  codeTextFg: 'brightWhite',
  codeMonochrome: false,
  linkFg: '#3B82F6',
}

const resolvePalette = (
  overrides?: Partial<MarkdownPalette>,
): MarkdownPalette => {
  const palette: MarkdownPalette = {
    ...defaultPalette,
    headingFg: { ...defaultPalette.headingFg },
  }

  if (!overrides) {
    return palette
  }

  const { headingFg, ...rest } = overrides
  Object.assign(palette, rest)

  if (headingFg) {
    palette.headingFg = {
      ...palette.headingFg,
      ...headingFg,
    }
  }

  return palette
}

const processor = unified()
  .use(remarkParse)
  .use(remarkGfm)
  .use(remarkBreaks)

type MarkdownNode = Content | Root

type InlineFallbackNode = Text | Strong | Emphasis

interface RenderState {
  palette: MarkdownPalette
  codeBlockWidth: number
  nextKey: () => string
  keysUsed: () => number
}

const createRenderState = (
  palette: MarkdownPalette,
  codeBlockWidth: number,
  firstKey = 0,
): RenderState => {
  let counter = firstKey
  return {
    palette,
    codeBlockWidth,
    nextKey: () => {
      counter += 1
      return `markdown-${counter}`
    },
    keysUsed: () => counter,
  }
}

// Unified trim helper with predicate
const trimTrailingNodes = (
  nodes: ReactNode[],
  predicate: (node: ReactNode) => boolean,
): ReactNode[] => {
  let end = nodes.length
  while (end > 0 && predicate(nodes[end - 1])) {
    end -= 1
  }
  return end === nodes.length ? nodes : nodes.slice(0, end)
}

const trimTrailingWhitespaceNodes = (nodes: ReactNode[]): ReactNode[] => {
  return trimTrailingNodes(
    nodes,
    (node) => typeof node === 'string' && node.trim().length === 0,
  )
}

const trimTrailingBreaks = (nodes: ReactNode[]): ReactNode[] => {
  return trimTrailingNodes(
    nodes,
    (node) => typeof node === 'string' && /^\n+$/.test(node),
  )
}

const splitNodesByNewline = (nodes: ReactNode[]): ReactNode[][] => {
  const lines: ReactNode[][] = [[]]
  nodes.forEach((node) => {
    if (typeof node === 'string') {
      const parts = node.split('\n')
      parts.forEach((part, idx) => {
        if (part.length > 0) {
          lines[lines.length - 1].push(part)
        }
        if (idx < parts.length - 1) {
          lines.push([])
        }
      })
    } else {
      lines[lines.length - 1].push(node)
    }
  })
  return lines
}

const hasUnescapedMarker = (value: string): boolean => {
  if (!value) {
    return false
  }
  const markers = ['**', '*']
  return markers.some((marker) => {
    let idx = value.indexOf(marker)
    while (idx !== -1) {
      let backslashes = 0
      for (let offset = idx - 1; offset >= 0 && value[offset] === '\\'; offset -= 1) {
        backslashes += 1
      }
      if (backslashes % 2 === 0) {
        return true
      }
      idx = value.indexOf(marker, idx + marker.length)
    }
    return false
  })
}

const findClosingDelimiter = (
  value: string,
  start: number,
  marker: string,
): number => {
  let idx = start
  while (idx < value.length) {
    idx = value.indexOf(marker, idx)
    if (idx === -1) {
      return -1
    }
    let backslashes = 0
    for (let offset = idx - 1; offset >= 0 && value[offset] === '\\'; offset -= 1) {
      backslashes += 1
    }
    if (backslashes % 2 === 0) {
      return idx
    }
    idx += marker.length
  }
  return -1
}

/**
 * Remark follows CommonMark's emphasis rules, which ignore some practical
 * patterns (e.g., `Other**.github/**`). This fallback splits leftover text
 * nodes on emphasis markers so we still render inline styling in those cases.
 */
const parseInlineFallback = (value: string): InlineFallbackNode[] => {
  if (!value || !hasUnescapedMarker(value)) {
    return [{ type: 'text', value }]
  }

  const nodes: InlineFallbackNode[] = []
  let buffer = ''

  const flushBuffer = () => {
    if (buffer.length > 0) {
      nodes.push({ type: 'text', value: buffer })
      buffer = ''
    }
  }

  let index = 0
  while (index < value.length) {
    const char = value[index]

    if (char === '*') {
      const markerChar = char
      const isDouble =
        index + 1 < value.length && value[index + 1] === markerChar
      const marker = isDouble ? markerChar.repeat(2) : markerChar
      const markerLength = marker.length

      let backslashes = 0
      for (
        let offset = index - 1;
        offset >= 0 && value[offset] === '\\';
        offset -= 1
      ) {
        backslashes += 1
      }

      if (backslashes % 2 === 1) {
        buffer += marker
        index += markerLength
        continue
      }

      const closing = findClosingDelimiter(value, index + markerLength, marker)
      if (closing === -1) {
        buffer += marker
        index += markerLength
        continue
      }

      const inner = value.slice(index + markerLength, closing)
      flushBuffer()
      const children = parseInlineFallback(inner).filter(
        (node) => !(node.type === 'text' && node.value.length === 0),
      )

      const emphasisNode: InlineFallbackNode =
        isDouble
          ? { type: 'strong', children }
          : { type: 'emphasis', children }

      nodes.push(emphasisNode)
      index = closing + markerLength
      continue
    }

    buffer += char
    index += 1
  }

  flushBuffer()

  if (nodes.length === 0) {
    return [{ type: 'text', value }]
  }

  return nodes
}

const applyInlineFallbackFormatting = (node: MarkdownNode): void => {
  if (!node || typeof node !== 'object') {
    return
  }

  const mutable = node as { children?: MarkdownNode[] }
  if (!Array.isArray(mutable.children)) {
    return
  }

  const nextChildren: MarkdownNode[] = []

  mutable.children.forEach((child) => {
    if (child.type === 'text') {
      const replacements = parseInlineFallback(child.value)
      const hasChanges =
        replacements.length !== 1 ||
        replacements[0].type !== 'text' ||
        replacements[0].value !== child.value

      if (hasChanges) {
        replacements.forEach((replacement) => {
          if (replacement.type === 'text') {
            nextChildren.push(replacement)
          } else {
            applyInlineFallbackFormatting(
              replacement as unknown as MarkdownNode,
            )
            nextChildren.push(replacement as unknown as MarkdownNode)
          }
        })
        return
      }
    } else {
      applyInlineFallbackFormatting(child as MarkdownNode)
    }

    nextChildren.push(child as MarkdownNode)
  })

  mutable.children = nextChildren
}

const getChildrenText = (children: MarkdownNode[]): string => {
  return children.map(nodeToPlainText).join('')
}

const nodeToPlainText = (node: MarkdownNode): string => {
  switch (node.type) {
    case 'root':
      return getChildrenText((node as Root).children as MarkdownNode[])

    case 'paragraph':
      return getChildrenText((node as Paragraph).children as MarkdownNode[]) + '\n\n'

    case 'text':
      return (node as Text).value

    case 'strong':
      return getChildrenText((node as Strong).children as MarkdownNode[])

    case 'emphasis':
      return getChildrenText((node as Emphasis).children as MarkdownNode[])

    case 'inlineCode':
      return (node as InlineCode).value

    case 'heading': {
      const heading = node as Heading
      const prefix = '#'.repeat(Math.max(1, Math.min(heading.depth, 6)))
      const content = getChildrenText(heading.children as MarkdownNode[])
      return `${prefix} ${content}\n\n`
    }

    case 'list': {
      const list = node as List
      return (
        list.children
          .map((item, idx) => {
            const marker = list.ordered ? `${(list.start ?? 1) + idx}. ` : '- '
            const text = getChildrenText((item as ListItem).children as MarkdownNode[]).trimEnd()
            return marker + text
          })
          .join('\n') + '\n\n'
      )
    }

    case 'listItem':
      return getChildrenText((node as ListItem).children as MarkdownNode[])

    case 'blockquote': {
      const blockquote = node as Blockquote
      const content = blockquote.children
        .map((child) => nodeToPlainText(child).replace(/^/gm, '> '))
        .join('')
      return `${content}\n\n`
    }

    case 'code': {
      const code = node as Code
      const header = code.lang ? `\`\`\`${code.lang}\n` : '```\n'
      return `${header}${code.value}\n\`\`\`\n\n`
    }

    case 'break':
      return '\n'

    case 'thematicBreak':
      return '---\n\n'

    case 'link': {
      const link = node as Link
      const label = link.children.length > 0
        ? getChildrenText(link.children as MarkdownNode[])
        : link.url
      return label
    }

    case 'table': {
      const table = node as Table
      return table.children
        .map((row) => {
          const cells = (row as TableRow).children as TableCell[]
          return cells.map((cell) => nodeToPlainText(cell)).join(' | ')
        })
        .join('\n') + '\n\n'
    }

    case 'tableRow':
      return (node as TableRow).children.map(nodeToPlainText).join(' | ')

    case 'tableCell':
      return getChildrenText((node as TableCell).children as MarkdownNode[])

    case 'delete': {
      // Strikethrough - just return the text content
      const deleteNode = node as any
      if (Array.isArray(deleteNode.children)) {
        return getChildrenText(deleteNode.children as MarkdownNode[])
      }
      return ''
    }

    default: {
      const anyNode = node as any
      if (Array.isArray(anyNode.children)) {
        return getChildrenText(anyNode.children as MarkdownNode[])
      }
      return ''
    }
  }
}

const renderNodes = (
  children: MarkdownNode[],
  state: RenderState,
  parentType: MarkdownNode['type'],
): ReactNode[] => {
  const results: ReactNode[] = []
  for (let index = 0; index < children.length; index += 1) {
    const child = children[index]
    const nextSibling = children[index + 1] as MarkdownNode | undefined
    results.push(...renderNode(child, state, parentType, nextSibling))
  }
  return results
}

const renderCodeBlock = (code: Code, state: RenderState): ReactNode[] => {
  const { palette, nextKey } = state
  const lines = code.value.split('\n')
  const nodes: ReactNode[] = []

  if (code.lang) {
    nodes.push(
      <span key={nextKey()} fg={palette.codeHeaderFg}>
        {`// ${code.lang}`}
      </span>,
      '\n',
    )
  }

  lines.forEach((line, index) => {
    const displayLine = line === '' ? ' ' : line
    nodes.push(
      <span
        key={nextKey()}
        fg={palette.codeTextFg}
        bg={palette.codeMonochrome ? undefined : palette.codeBackground}
      >
        {displayLine}
      </span>,
    )
    if (index < lines.length - 1) {
      nodes.push('\n')
    }
  })

  nodes.push('\n\n')
  return nodes
}

const renderBlockquote = (
  blockquote: Blockquote,
  state: RenderState,
): ReactNode[] => {
  const { palette, nextKey } = state
  const childNodes = renderNodes(
    blockquote.children as MarkdownNode[],
    state,
    blockquote.type,
  )
  const lines = splitNodesByNewline(childNodes)
  const nodes: ReactNode[] = []

  lines.forEach((line, index) => {
    if (line.length === 0) {
      return
    }
    nodes.push(
      <span key={nextKey()} fg={palette.blockquoteBorderFg}>
        {'> '}
      </span>,
    )
    nodes.push(
      <span key={nextKey()} fg={palette.blockquoteTextFg}>
        {wrapSegmentsInFragments(line, nextKey())}
      </span>,
    )
    if (index < lines.length - 1) {
      nodes.push('\n')
    }
  })

  nodes.push('\n\n')
  return nodes
}

const renderList = (list: List, state: RenderState): ReactNode[] => {
  const { palette, nextKey } = state
  const nodes: ReactNode[] = []
  const start = list.start ?? 1

  list.children.forEach((item, idx) => {
    const listItem = item as ListItem
    const marker =
      listItem.checked === true
        ? '[x] '
        : listItem.checked === false
          ? '[ ] '
          : list.ordered
            ? `${start + idx}. `
            : '- '

    nodes.push(
      <span key={nextKey()} fg={palette.listBulletFg}>
        {marker}
      </span>,
    )

    const itemNodes = trimTrailingBreaks(
      renderNodes(listItem.children as MarkdownNode[], state, listItem.type),
    )
    if (itemNodes.length === 0) {
      nodes.push('\n')
    } else {
      nodes.push(
        <KeyedFragment key={nextKey()}>
          {wrapSegmentsInFragments(itemNodes, nextKey())}
        </KeyedFragment>,
      )
      nodes.push('\n')
    }
  })

  if (nodes.length > 0) {
    nodes.push('\n')
  }

  return nodes
}

const renderHeading = (heading: Heading, state: RenderState): ReactNode[] => {
  const { palette, nextKey } = state
  const depth = Math.max(1, Math.min(heading.depth, 6))
  const color = palette.headingFg[depth] ?? palette.headingFg[6]
  const childNodes = renderNodes(
    heading.children as MarkdownNode[],
    state,
    heading.type,
  )

  return [
    <span key={nextKey()} fg={color} attributes={TextAttributes.BOLD}>
      {childNodes.map((segment, idx) => (
        <KeyedFragment key={nextKey() + '-' + idx}>{segment}</KeyedFragment>
      ))}
    </span>,
    '\n\n',
  ]
}

const renderInlineCode = (
  inlineCode: InlineCode,
  state: RenderState,
): ReactNode[] => {
  const { palette, nextKey } = state
  const content = inlineCode.value || ' '
  return [
    <span
      key={nextKey()}
      fg={palette.inlineCodeFg}
      bg={palette.codeMonochrome ? undefined : palette.codeBackground}
      attributes={TextAttributes.BOLD}
    >
      {` ${content} `}
    </span>,
  ]
}

const renderLink = (link: Link, state: RenderState): ReactNode[] => {
  const { palette, nextKey } = state
  const labelNodes = renderNodes(
    link.children as MarkdownNode[],
    state,
    link.type,
  )
  const label = labelNodes.length > 0 ? labelNodes : [link.url]

  return [
    <span key={nextKey()} fg={palette.linkFg}>
      {wrapSegmentsInFragments(label, nextKey())}
    </span>,
  ]
}

/**
 * Wraps text to fit within a specified width, returning an array of lines.
 * Uses stringWidth to properly measure Unicode and wide characters.
 * Performs word-wrapping where possible, falling back to character-level
 * breaking for words that exceed the column width.
 */
const wrapText = (text: string, maxWidth: number): string[] => {
  if (maxWidth < 1) return ['']
  if (!text) return ['']
  const textWidth = stringWidth(text)
  if (textWidth <= maxWidth) return [text]

  const lines: string[] = []
  let currentLine = ''
  let currentWidth = 0
  const tokens = text.split(/(\s+)/)

  for (const token of tokens) {
    if (!token) continue
    const tokenWidth = stringWidth(token)
    const isWhitespace = /^\s+$/.test(token)

    // Skip leading whitespace on new lines
    if (isWhitespace && currentWidth === 0) continue

    if (tokenWidth > maxWidth && !isWhitespace) {
      // Break long words character by character
      for (const char of token) {
        const charWidth = stringWidth(char)
        if (currentWidth + charWidth > maxWidth) {
          if (currentLine) lines.push(currentLine)
          currentLine = char
          currentWidth = charWidth
        } else {
          currentLine += char
          currentWidth += charWidth
        }
      }
    } else if (currentWidth + tokenWidth > maxWidth) {
      if (currentLine) lines.push(currentLine.trimEnd())
      currentLine = isWhitespace ? '' : token
      currentWidth = isWhitespace ? 0 : tokenWidth
    } else {
      currentLine += token
      currentWidth += tokenWidth
    }
  }

  if (currentLine) lines.push(currentLine.trimEnd())
  return lines.length > 0 ? lines : ['']
}

/**
 * Pads text to reach exact width using spaces.
 */
const padText = (text: string, targetWidth: number): string => {
  const currentWidth = stringWidth(text)
  if (currentWidth >= targetWidth) return text
  return text + ' '.repeat(targetWidth - currentWidth)
}

const renderTable = (table: Table, state: RenderState): ReactNode[] => {
  const { palette, nextKey, codeBlockWidth } = state
  const nodes: ReactNode[] = []

  // Extract all rows and their plain text content
  const rows = table.children.map((row) => {
    const cells = (row as TableRow).children as TableCell[]
    return cells.map((cell) => nodeToPlainText(cell).trim())
  })

  if (rows.length === 0) return nodes

  // Determine number of columns
  const numCols = Math.max(...rows.map((r) => r.length))
  if (numCols === 0) return nodes

  // Calculate natural column widths (minimum 3 chars per column)
  const naturalWidths: number[] = Array(numCols).fill(3)
  for (const row of rows) {
    for (let i = 0; i < row.length; i++) {
      const cellWidth = stringWidth(row[i] || '')
      naturalWidths[i] = Math.max(naturalWidths[i], cellWidth)
    }
  }

  // Calculate total width needed:
  // Each column has its content width
  // Separators: " │ " between columns (3 chars each), none at edges
  const separatorWidth = 3 // ' │ '
  const numSeparators = numCols - 1
  const totalNaturalWidth =
    naturalWidths.reduce((a, b) => a + b, 0) + numSeparators * separatorWidth

  // Available width for the table (leave some margin)
  const availableWidth = Math.max(20, codeBlockWidth - 2)

  // Calculate final column widths
  let columnWidths: number[]
  if (totalNaturalWidth <= availableWidth) {
    // Table fits - use natural widths
    columnWidths = naturalWidths
  } else {
    // Table too wide - proportionally shrink columns
    const availableForContent = availableWidth - numSeparators * separatorWidth
    const totalNaturalContent = naturalWidths.reduce((a, b) => a + b, 0)
    const scale = availableForContent / totalNaturalContent
    
    columnWidths = naturalWidths.map((w) => {
      // Minimum 3 chars, scale the rest
      return Math.max(3, Math.floor(w * scale))
    })
    
    // Distribute any remaining width to columns that were clamped
    let usedWidth = columnWidths.reduce((a, b) => a + b, 0)
    let remaining = availableForContent - usedWidth
    for (let i = 0; i < columnWidths.length && remaining > 0; i++) {
      if (columnWidths[i] < naturalWidths[i]) {
        const add = Math.min(remaining, naturalWidths[i] - columnWidths[i])
        columnWidths[i] += add
        remaining -= add
      }
    }
  }

  // Helper to render a horizontal separator line
  const renderSeparator = (leftChar: string, midChar: string, rightChar: string): void => {
    let line = leftChar
    columnWidths.forEach((width, idx) => {
      line += '─'.repeat(width + 2) // +2 for padding spaces
      line += idx < columnWidths.length - 1 ? midChar : rightChar
    })
    nodes.push(
      <span key={nextKey()} fg={palette.dividerFg}>
        {line}
      </span>,
    )
    nodes.push('\n')
  }

  // Pre-wrap all cell contents so we know the height of each row
  const wrappedRows: string[][][] = rows.map((row) =>
    Array.from({ length: numCols }, (_, i) => {
      const cellText = row[i] || ''
      return wrapText(cellText, columnWidths[i])
    }),
  )

  // Render top border
  renderSeparator('┌', '┬', '┐')

  // Render each row with word-wrapped cells
  wrappedRows.forEach((wrappedCells, rowIdx) => {
    const isHeader = rowIdx === 0
    const rowHeight = Math.max(...wrappedCells.map((lines) => lines.length), 1)

    // Render each visual line in the row
    for (let lineIdx = 0; lineIdx < rowHeight; lineIdx++) {
      for (let cellIdx = 0; cellIdx < numCols; cellIdx++) {
        const colWidth = columnWidths[cellIdx]
        const lineText = wrappedCells[cellIdx][lineIdx] || ''
        const displayText = padText(lineText, colWidth)

        // Left border for first cell
        if (cellIdx === 0) {
          nodes.push(
            <span key={nextKey()} fg={palette.dividerFg}>
              │
            </span>,
          )
        }

        // Cell content with padding
        nodes.push(
          <span
            key={nextKey()}
            fg={isHeader ? palette.headingFg[3] : undefined}
            attributes={isHeader ? TextAttributes.BOLD : undefined}
          >
            {' '}
            {displayText}
            {' '}
          </span>,
        )

        // Separator or right border
        nodes.push(
          <span key={nextKey()} fg={palette.dividerFg}>
            │
          </span>,
        )
      }
      nodes.push('\n')
    }

    // Add separator line after header
    if (isHeader) {
      renderSeparator('├', '┼', '┤')
    }
  })

  // Render bottom border
  renderSeparator('└', '┴', '┘')

  nodes.push('\n')
  return nodes
}

const renderNode = (
  node: MarkdownNode,
  state: RenderState,
  parentType: MarkdownNode['type'],
  nextSibling?: MarkdownNode,
): ReactNode[] => {
  switch (node.type) {
    case 'root':
      return renderNodes(
        (node as Root).children as MarkdownNode[],
        state,
        node.type,
      )

    case 'paragraph': {
      const children = renderNodes(
        (node as Paragraph).children as MarkdownNode[],
        state,
        node.type,
      )
      const nodes = [...children]
      if (parentType === 'listItem') {
        nodes.push('\n')
      } else if (parentType === 'blockquote') {
        nodes.push('\n')
      } else {
        const isTightFollowup =
          parentType === 'root' &&
          nextSibling &&
          (nextSibling.type === 'blockquote' || nextSibling.type === 'list')
        nodes.push(isTightFollowup ? '\n' : '\n\n')
      }
      return nodes
    }

    case 'text':
      return [(node as Text).value]

    case 'strong': {
      const children = renderNodes(
        (node as Strong).children as MarkdownNode[],
        state,
        node.type,
      )
      return [
        <span key={state.nextKey()} attributes={TextAttributes.BOLD}>
          {wrapSegmentsInFragments(children, state.nextKey())}
        </span>,
      ]
    }

    case 'emphasis': {
      const children = renderNodes(
        (node as Emphasis).children as MarkdownNode[],
        state,
        node.type,
      )
      return [
        <span key={state.nextKey()} attributes={TextAttributes.ITALIC}>
          {wrapSegmentsInFragments(children, state.nextKey())}
        </span>,
      ]
    }

    case 'inlineCode':
      return renderInlineCode(node as InlineCode, state)

    case 'heading':
      return renderHeading(node as Heading, state)

    case 'list':
      return renderList(node as List, state)

    case 'listItem': {
      return renderNodes(
        (node as ListItem).children as MarkdownNode[],
        state,
        node.type,
      )
    }

    case 'blockquote':
      return renderBlockquote(node as Blockquote, state)

    case 'code':
      return renderCodeBlock(node as Code, state)

    case 'break':
      return ['\n']

    case 'thematicBreak': {
      const width = Math.max(10, Math.min(state.codeBlockWidth, 80))
      const divider = '─'.repeat(width)
      return [
        <span key={state.nextKey()} fg={state.palette.dividerFg}>
          {divider}
        </span>,
        '\n\n',
      ]
    }

    case 'link':
      return renderLink(node as Link, state)

    case 'table':
      return renderTable(node as Table, state)

    case 'delete': {
      // Strikethrough from GFM
      const anyNode = node as any
      const children = renderNodes(
        anyNode.children as MarkdownNode[],
        state,
        node.type,
      )
      return [
        <span key={state.nextKey()} attributes={TextAttributes.DIM}>
          {wrapSegmentsInFragments(children, state.nextKey())}
        </span>,
      ]
    }

    default: {
      const fallbackText = nodeToPlainText(node)
      if (fallbackText) {
        return [fallbackText]
      }

      const anyNode = node as any
      if (Array.isArray(anyNode.children)) {
        return renderNodes(anyNode.children as MarkdownNode[], state, node.type)
      }

      return []
    }
  }
}

const normalizeOutput = (nodes: ReactNode[]): ReactNode => {
  const trimmed = trimTrailingWhitespaceNodes(nodes)
  if (trimmed.length === 0) {
    return ''
  }
  if (trimmed.length === 1) {
    return trimmed[0]
  }
  return (
    <>
      {trimmed.map((node, idx) => (
        <KeyedFragment key={`markdown-out-${idx}`}>{node}</KeyedFragment>
      ))}
    </>
  )
}

/** Parse and render to the unnormalized node list, continuing `state`'s keys. */
const renderRawNodes = (markdown: string, state: RenderState): ReactNode[] => {
  const ast = processor.parse(markdown) as Root
  applyInlineFallbackFormatting(ast)
  return renderNode(ast, state, ast.type, undefined)
}

export function renderMarkdown(
  markdown: string,
  options: MarkdownRenderOptions = {},
): ReactNode {
  try {
    const palette = resolvePalette(options.palette)
    const codeBlockWidth = options.codeBlockWidth ?? 80
    const state = createRenderState(palette, codeBlockWidth)
    return normalizeOutput(renderRawNodes(markdown, state))
  } catch (error) {
    logger.error(error, 'Failed to parse markdown')
    return markdown
  }
}

export function hasMarkdown(content: string): boolean {
  return /[*_`#>\-\+]|\[.*\]\(.*\)|```/.test(content)
}

type OpenFence = { char: string; length: number; index: number }

// Any indent or blockquote prefix, so a fence nested in a list or quote counts.
const LOOSE_FENCE_LINE = /^[ \t>]*(`{3,}|~{3,})(.*)$/

/**
 * The fence still open after `line` (which starts at `lineStart`), given the
 * one open before it. Only a run that starts its line opens a fence, and a
 * backtick run whose info string holds a backtick opens nothing (CommonMark),
 * so ``` mid-sentence or in ``` a`b is text. A tilde fence is tracked so a
 * ``` inside it is code.
 */
const nextOpenFence = (
  open: OpenFence | null,
  line: string,
  lineStart: number,
): OpenFence | null => {
  const match = LOOSE_FENCE_LINE.exec(line)
  if (!match) return open
  const [whole, run, rest] = match
  if (open === null) {
    if (run[0] === '`' && rest.includes('`')) return null
    return {
      char: run[0],
      length: run.length,
      index: lineStart + whole.indexOf(run),
    }
  }
  const closes =
    run[0] === open.char && run.length >= open.length && rest.trim() === ''
  return closes ? null : open
}

/** Offset of the ``` that opens a backtick fence still open at the end of
 *  `content`, or -1. */
const openBacktickFenceIndex = (content: string): number => {
  let open: OpenFence | null = null
  let lineStart = 0
  while (true) {
    const newline = content.indexOf('\n', lineStart)
    const lineEnd = newline === -1 ? content.length : newline
    const line = content.slice(lineStart, lineEnd).replace(/\r$/, '')
    open = nextOpenFence(open, line, lineStart)
    if (newline === -1) break
    lineStart = newline + 1
  }
  return open?.char === '`' ? open.index : -1
}

export function hasIncompleteCodeFence(content: string): boolean {
  return openBacktickFenceIndex(content) !== -1
}

const mergeStreamingSegments = (segments: ReactNode[]): ReactNode => {
  if (segments.length === 0) {
    return ''
  }
  if (segments.length === 1) {
    return segments[0]
  }

  return (
    <>
      {segments.map((segment, idx) => (
        <KeyedFragment key={`stream-segment-${idx}`}>
          {segment}
        </KeyedFragment>
      ))}
    </>
  )
}

export function renderStreamingMarkdown(
  content: string,
  options: MarkdownRenderOptions = {},
): ReactNode {
  if (!hasMarkdown(content)) {
    return content
  }

  const lastFenceIndex = openBacktickFenceIndex(content)
  if (lastFenceIndex === -1) {
    return renderMarkdown(content, options)
  }

  const completeSection = content.slice(0, lastFenceIndex)
  const pendingSection = content.slice(lastFenceIndex)

  const segments: ReactNode[] = []

  if (completeSection.length > 0) {
    segments.push(renderMarkdown(completeSection, options))
  }

  if (pendingSection.length > 0) {
    segments.push(pendingSection)
  }

  return mergeStreamingSegments(segments)
}

/**
 * What a streaming message has already rendered: the committed prefix of its
 * text and that prefix's unnormalized nodes. One per streaming message.
 */
export type StreamingMarkdownCache = {
  optionsKey: string
  text: string
  nodes: ReactNode[]
  keysUsed: number
  /** The text holds markdown whose meaning crosses blank lines. */
  nonLocal: boolean
  /** A non-local reply's last parsed frame and the text it covers. */
  parsed: { text: string; node: ReactNode } | null
  /** Clock time before which a non-local reply is not parsed again. */
  nextParseAt: number
}

export const createStreamingMarkdownCache = (): StreamingMarkdownCache => ({
  optionsKey: '',
  text: '',
  nodes: [],
  keysUsed: 0,
  nonLocal: false,
  parsed: null,
  nextParseAt: 0,
})

// Link and footnote definitions resolve references anywhere in the document,
// and these HTML blocks run past blank lines, so after any of them the reply
// is never split again.
const NON_LOCAL_MARKDOWN =
  /^ {0,3}\[[^\]\n]*\]:|<!--|<\?|<!\[CDATA\[|<(?:script|pre|style|textarea)\b/im
// Definitions also reach back into text already committed.
const DEFINITION = /^ {0,3}\[[^\]\n]*\]:/m
// Past that point each parse covers the rest of the reply, so it runs at most
// a few times a second and at most a third of the time.
const NON_LOCAL_PARSE_GAP_MS = 250
const NON_LOCAL_GAP_PER_PARSE_MS = 2
const LIST_MARKER = /^(?:[-*+]|\d{1,9}[.)])(?:[ \t]|$)/
const FENCE_OPEN = /^ {0,3}(`{3,}|~{3,})(.*)$/
const FENCE_CLOSE = /^ {0,3}(`{3,}|~{3,})[ \t]*$/

/** A line that, after a blank line, can only start a new top-level block. */
const startsFreshBlock = (line: string): boolean =>
  line.length > 0 &&
  line[0] !== ' ' &&
  line[0] !== '\t' &&
  line[0] !== '>' &&
  line[0] !== '<' &&
  !LIST_MARKER.test(line)

/**
 * The offset of the last line start in `text` after `from` where the text can
 * be cut without changing how either side parses or renders: outside any code
 * fence, after a blank line, before a complete line that cannot continue a
 * list, blockquote, indented code or HTML block, and with no fence open by
 * nextOpenFence's reading (the one hasIncompleteCodeFence uses). Returns `from`
 * when there is none. `from` must itself be such a line start.
 */
const lastSafeBoundary = (text: string, from: number): number => {
  let best = from
  let fence: { char: string; length: number } | null = null
  let previousBlank = false
  let looseFence: OpenFence | null = null
  let lineStart = from
  while (lineStart < text.length) {
    const newline = text.indexOf('\n', lineStart)
    // The unterminated last line can still grow into something else.
    if (newline === -1) break
    const line = text.slice(lineStart, newline).replace(/\r$/, '')
    if (
      fence === null &&
      previousBlank &&
      looseFence === null &&
      lineStart > from &&
      startsFreshBlock(line)
    ) {
      best = lineStart
    }
    looseFence = nextOpenFence(looseFence, line, lineStart)
    if (fence === null) {
      const open = FENCE_OPEN.exec(line)
      if (open && !(open[1][0] === '`' && open[2].includes('`'))) {
        fence = { char: open[1][0], length: open[1].length }
      }
    } else {
      const close = FENCE_CLOSE.exec(line)
      if (
        close &&
        close[1][0] === fence.char &&
        close[1].length >= fence.length
      ) {
        fence = null
      }
    }
    previousBlank = line.trim().length === 0
    lineStart = newline + 1
  }
  return best
}

/**
 * renderStreamingMarkdown, without re-parsing what earlier calls rendered.
 *
 * Re-parsing the whole reply on every flush is linear in its length, so a long
 * reply falls behind its own stream (a 50 KB reply costs ~50 ms per flush, a
 * 200 KB one ~260 ms). Text before the last safe boundary (lastSafeBoundary)
 * parses to the same blocks alone as it does in the whole text, so its nodes
 * are rendered once and kept, with the key counter continued so the result is
 * the element tree renderStreamingMarkdown(content) would return.
 *
 * Once the reply turns non-local (NON_LOCAL_MARKDOWN) nothing more is
 * committed, and each parse covers everything after the commit. Those parses
 * are spaced out on `clock`; between them the frame is the last parse with
 * the newer text after it as plain text (nonLocalFrame), and
 * streamingMarkdownParseDue says when the next one may run.
 */
export function renderStreamingMarkdownIncremental(
  content: string,
  options: MarkdownRenderOptions,
  cache: StreamingMarkdownCache,
  clock: () => number = () => performance.now(),
): ReactNode {
  if (!hasMarkdown(content)) {
    return content
  }

  const optionsKey = JSON.stringify([
    options.codeBlockWidth ?? 80,
    options.palette ?? null,
  ])
  if (cache.optionsKey !== optionsKey || !content.startsWith(cache.text)) {
    Object.assign(cache, createStreamingMarkdownCache(), { optionsKey })
  }
  if (!cache.nonLocal && NON_LOCAL_MARKDOWN.test(content.slice(cache.text.length))) {
    cache.nonLocal = true
  }

  try {
    const palette = resolvePalette(options.palette)
    const codeBlockWidth = options.codeBlockWidth ?? 80

    if (cache.nonLocal) {
      const { parsed } = cache
      const start = clock()
      if (parsed && content.startsWith(parsed.text) && start < cache.nextParseAt) {
        return nonLocalFrame(parsed.node, content.slice(parsed.text.length))
      }
      if (cache.text.length > 0 && DEFINITION.test(content.slice(cache.text.length))) {
        Object.assign(cache, createStreamingMarkdownCache(), {
          optionsKey,
          nonLocal: true,
        })
      }
      const node = renderAfterCommit(content, cache, palette, codeBlockWidth)
      const end = clock()
      cache.parsed = { text: content, node }
      cache.nextParseAt =
        end + Math.max(NON_LOCAL_PARSE_GAP_MS, NON_LOCAL_GAP_PER_PARSE_MS * (end - start))
      return nonLocalFrame(node, '')
    }

    const boundary = lastSafeBoundary(content, cache.text.length)
    if (boundary > cache.text.length) {
      const state = createRenderState(palette, codeBlockWidth, cache.keysUsed)
      cache.nodes.push(
        ...renderRawNodes(content.slice(cache.text.length, boundary), state),
      )
      cache.keysUsed = state.keysUsed()
      cache.text = content.slice(0, boundary)
    }
    return renderAfterCommit(content, cache, palette, codeBlockWidth)
  } catch {
    Object.assign(cache, createStreamingMarkdownCache(), { optionsKey })
    return renderStreamingMarkdown(content, options)
  }
}

/**
 * How long until a non-local reply's frame should be parsed again, or null
 * when the frame already shows `content` parsed. A reply that stops growing
 * mid-stream still gets its last parse this way.
 */
export function streamingMarkdownParseDue(
  content: string,
  cache: StreamingMarkdownCache,
  clock: () => number = () => performance.now(),
): number | null {
  if (!cache.nonLocal || cache.parsed === null || cache.parsed.text === content) {
    return null
  }
  return Math.max(0, cache.nextParseAt - clock())
}

/** The committed nodes plus `content` after the commit, as one frame. */
const renderAfterCommit = (
  content: string,
  cache: StreamingMarkdownCache,
  palette: MarkdownPalette,
  codeBlockWidth: number,
): ReactNode => {
  const tail = content.slice(cache.text.length)
  const state = createRenderState(palette, codeBlockWidth, cache.keysUsed)
  const lastFenceIndex = openBacktickFenceIndex(tail)
  if (lastFenceIndex === -1) {
    return normalizeOutput([...cache.nodes, ...renderRawNodes(tail, state)])
  }

  const segments: ReactNode[] = []
  if (cache.text.length + lastFenceIndex > 0) {
    segments.push(
      normalizeOutput([
        ...cache.nodes,
        ...renderRawNodes(tail.slice(0, lastFenceIndex), state),
      ]),
    )
  }
  segments.push(tail.slice(lastFenceIndex))
  return mergeStreamingSegments(segments)
}

/**
 * A parsed frame with the not yet parsed text after it. Parsed and stale frames
 * share this shape, so React keeps the parsed elements between parses.
 */
const nonLocalFrame = (parsed: ReactNode, unparsed: string): ReactNode => (
  <>
    <KeyedFragment key="stream-parsed">{parsed}</KeyedFragment>
    <KeyedFragment key="stream-unparsed">{unparsed || null}</KeyedFragment>
  </>
)
