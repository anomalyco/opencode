import { describe, expect, test } from 'bun:test'

import { markRunningAgentsAsCancelled } from '../block-operations'
import { createAgentBlock } from '../message-block-helpers'
import { applyToolInput } from '../tool-input-blocks'

import type { ContentBlock } from '../../types/chat'
import type { PrintModeToolInput } from '@codebuff/common/types/print-mode'

const input = (
  delta: string,
  extra: Partial<PrintModeToolInput> = {},
): PrintModeToolInput => ({
  type: 'tool_input',
  inputId: 'p1',
  toolName: 'write_file',
  delta,
  ...extra,
})

const previews = (blocks: ContentBlock[]): string[] =>
  blocks.flatMap((block) =>
    block.type === 'tool-input'
      ? [`${block.toolName}: ${block.text}`]
      : block.type === 'agent'
        ? previews(block.blocks ?? []).map((p) => `${block.agentId} > ${p}`)
        : [],
  )

describe('applyToolInput', () => {
  test('grows one preview as the arguments stream, and drops it when the call finishes', () => {
    let blocks: ContentBlock[] = [{ type: 'text', content: 'Writing it.' }]
    for (const delta of ['', '{"path":"a.ts",', '"content":"x']) {
      blocks = applyToolInput(blocks, input(delta))
    }
    expect(previews(blocks)).toEqual(['write_file: {"path":"a.ts","content":"x'])
    expect(blocks[0]).toEqual({ type: 'text', content: 'Writing it.' })

    blocks = applyToolInput(blocks, input('', { done: true }))
    expect(previews(blocks)).toEqual([])
    expect(blocks).toEqual([{ type: 'text', content: 'Writing it.' }])
  })

  test("puts a subagent's call inside that agent", () => {
    const agent = createAgentBlock({ agentId: 'sub', agentType: 'editor' })
    let blocks: ContentBlock[] = [agent]
    blocks = applyToolInput(
      blocks,
      input('{"pa', { agentId: 'sub', parentAgentId: 'root' }),
    )
    blocks = applyToolInput(
      blocks,
      input('th"', { agentId: 'sub', parentAgentId: 'root' }),
    )
    expect(previews(blocks)).toEqual(['sub > write_file: {"path"'])
  })

  test('a stopped turn leaves no preview behind', () => {
    const agent = createAgentBlock({ agentId: 'sub', agentType: 'editor' })
    let blocks: ContentBlock[] = [agent]
    blocks = applyToolInput(blocks, input('{"a"', { inputId: 'p1' }))
    blocks = applyToolInput(
      blocks,
      input('{"b"', { inputId: 'p2', agentId: 'sub', parentAgentId: 'root' }),
    )
    expect(previews(blocks)).toHaveLength(2)
    expect(previews(markRunningAgentsAsCancelled(blocks))).toEqual([])
  })
})
