import { describe, expect, test } from 'bun:test'

import {
  capToolResult,
  readToolOutput,
  TOOL_OUTPUT_CAP_CHARS,
} from '../tool-output-cap'

import type { ToolMessage } from '@codebuff/common/types/messages/codebuff-message'
import type { AgentState } from '@codebuff/common/types/session-state'

const TOOLS = ['run_terminal_command', 'read_tool_output']

function terminal(stdout: string, id = 'call_1'): ToolMessage {
  return {
    role: 'tool',
    toolName: 'run_terminal_command',
    toolCallId: id,
    content: [{ type: 'json', value: { command: 'x', stdout, exitCode: 0 } }],
  }
}

const lines = (n: number) =>
  Array.from({ length: n }, (_, i) => `line ${i}`).join('\n')

describe('capToolResult', () => {
  test('keeps a short result as it is', () => {
    const state: Pick<AgentState, 'toolOutputs'> = {}
    const result = terminal('ok')
    expect(capToolResult(result, state, TOOLS)).toBe(result)
    expect(state.toolOutputs).toBeUndefined()
  })

  test('does nothing when the agent cannot read the rest', () => {
    const state: Pick<AgentState, 'toolOutputs'> = {}
    const result = terminal(lines(15_000))
    expect(capToolResult(result, state, ['run_terminal_command'])).toBe(result)
  })

  test('keeps start and end, and every cut character can be read back', () => {
    const state: Pick<AgentState, 'toolOutputs'> = {}
    const full = lines(15_000)
    const result = terminal(full)
    const capped = capToolResult(result, state, TOOLS)

    const part = capped.content[0] as { type: 'json'; value: any }
    expect(JSON.stringify(part.value).length).toBeLessThan(
      TOOL_OUTPUT_CAP_CHARS + 500,
    )
    expect(part.value.stdout.startsWith('line 0\n')).toBe(true)
    expect(part.value.stdout.endsWith('line 14999')).toBe(true)
    // The original result, which the UI and traces get, is unchanged.
    expect((result.content[0] as any).value.stdout).toBe(full)

    const note = part.value.stdout.match(/read_tool_output (\{.*\})\]/)
    const args = JSON.parse(note![1])
    expect(args).toMatchObject({ id: 'call_1', field: 'stdout' })

    let text = full.slice(0, args.offset)
    let offset: number | undefined = args.offset
    while (offset !== undefined) {
      const page = readToolOutput(state, { ...args, offset }) as any
      text += page.text
      offset = page.nextOffset
    }
    const tail = part.value.stdout.slice(part.value.stdout.indexOf(']\n') + 2)
    expect(text + tail).toBe(full)
  })

  test('keeps only the newest results', () => {
    const state: Pick<AgentState, 'toolOutputs'> = {}
    for (let i = 0; i < 8; i++) {
      capToolResult(terminal(lines(5_000), `call_${i}`), state, TOOLS)
    }
    expect(Object.keys(state.toolOutputs!)).toEqual([
      'call_3',
      'call_4',
      'call_5',
      'call_6',
      'call_7',
    ])
    expect(readToolOutput(state, { id: 'call_0' })).toHaveProperty('error')
  })
})
