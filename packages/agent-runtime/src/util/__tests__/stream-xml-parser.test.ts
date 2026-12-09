import { describe, expect, it } from 'bun:test'

import {
  createStreamParserState,
  parseStreamChunk,
} from '../stream-xml-parser'

import type { ParsedToolCall } from '../stream-xml-parser'

describe('stream-xml-parser', () => {
  describe('parseStreamChunk', () => {
    it('should pass through plain text without tool calls', () => {
      const state = createStreamParserState()
      const result = parseStreamChunk('Hello, world!', state)

      expect(result.filteredText).toBe('Hello, world!')
      expect(result.toolCalls).toEqual([])
    })

    it('should extract a complete tool call in a single chunk', () => {
      const state = createStreamParserState()
      const chunk = `<codebuff_tool_call>
{"cb_tool_name": "test_tool", "path": "foo.ts"}
</codebuff_tool_call>`

      const result = parseStreamChunk(chunk, state)

      expect(result.filteredText).toBe('')
      expect(result.toolCalls).toHaveLength(1)
      expect(result.toolCalls[0].toolName).toBe('test_tool')
      expect(result.toolCalls[0].input).toEqual({ path: 'foo.ts' })
    })

    it('should extract tool call and preserve text before and after', () => {
      const state = createStreamParserState()
      const chunk = `Before text
<codebuff_tool_call>
{"cb_tool_name": "test_tool"}
</codebuff_tool_call>
After text`

      const result = parseStreamChunk(chunk, state)

      expect(result.filteredText).toBe('Before text\n\nAfter text')
      expect(result.toolCalls).toHaveLength(1)
      expect(result.toolCalls[0].toolName).toBe('test_tool')
    })

    it('should handle tool call split across multiple chunks', () => {
      const state = createStreamParserState()

      // First chunk: start tag and partial content
      const result1 = parseStreamChunk('<codebuff_tool_call>\n{"cb_tool', state)
      expect(result1.filteredText).toBe('')
      expect(result1.toolCalls).toEqual([])

      // Second chunk: rest of content and end tag
      const result2 = parseStreamChunk('_name": "test_tool"}\n</codebuff_tool_call>', state)
      expect(result2.filteredText).toBe('')
      expect(result2.toolCalls).toHaveLength(1)
      expect(result2.toolCalls[0].toolName).toBe('test_tool')
    })

    it('should handle partial start tag at chunk boundary', () => {
      const state = createStreamParserState()

      // First chunk ends with partial start tag
      const result1 = parseStreamChunk('Some text<codebuff', state)
      expect(result1.filteredText).toBe('Some text')
      expect(result1.toolCalls).toEqual([])

      // Second chunk completes the start tag
      const result2 = parseStreamChunk('_tool_call>\n{"cb_tool_name": "test"}\n</codebuff_tool_call>', state)
      expect(result2.filteredText).toBe('')
      expect(result2.toolCalls).toHaveLength(1)
    })

    it('should handle multiple tool calls in sequence', () => {
      const state = createStreamParserState()
      const chunk = `<codebuff_tool_call>
{"cb_tool_name": "tool_a"}
</codebuff_tool_call>
Middle text
<codebuff_tool_call>
{"cb_tool_name": "tool_b"}
</codebuff_tool_call>`

      const result = parseStreamChunk(chunk, state)

      expect(result.filteredText).toBe('\nMiddle text\n')
      expect(result.toolCalls).toHaveLength(2)
      expect(result.toolCalls[0].toolName).toBe('tool_a')
      expect(result.toolCalls[1].toolName).toBe('tool_b')
    })

    it('should handle empty chunks', () => {
      const state = createStreamParserState()
      const result = parseStreamChunk('', state)

      expect(result.filteredText).toBe('')
      expect(result.toolCalls).toEqual([])
    })

    it('should remove cb_easp from input', () => {
      const state = createStreamParserState()
      const chunk = `<codebuff_tool_call>
{"cb_tool_name": "test", "cb_easp": true, "path": "foo.ts"}
</codebuff_tool_call>`

      const result = parseStreamChunk(chunk, state)

      expect(result.toolCalls).toHaveLength(1)
      expect(result.toolCalls[0].input).toEqual({ path: 'foo.ts' })
      expect(result.toolCalls[0].input).not.toHaveProperty('cb_easp')
    })

    it('should handle tool call without newlines after/before tags', () => {
      const state = createStreamParserState()
      // No newline after start tag or before end tag
      const chunk = `<codebuff_tool_call>{"cb_tool_name": "test_tool"}</codebuff_tool_call>`

      const result = parseStreamChunk(chunk, state)

      expect(result.filteredText).toBe('')
      expect(result.toolCalls).toHaveLength(1)
      expect(result.toolCalls[0].toolName).toBe('test_tool')
    })

    it('should handle tool call with CRLF line endings', () => {
      const state = createStreamParserState()
      const chunk = `<codebuff_tool_call>\r\n{"cb_tool_name": "test_tool"}\r\n</codebuff_tool_call>`

      const result = parseStreamChunk(chunk, state)

      expect(result.filteredText).toBe('')
      expect(result.toolCalls).toHaveLength(1)
      expect(result.toolCalls[0].toolName).toBe('test_tool')
    })

    it('should handle tool call with extra whitespace', () => {
      const state = createStreamParserState()
      const chunk = `<codebuff_tool_call>  
  {"cb_tool_name": "test_tool"}  
  </codebuff_tool_call>`

      const result = parseStreamChunk(chunk, state)

      expect(result.filteredText).toBe('')
      expect(result.toolCalls).toHaveLength(1)
      expect(result.toolCalls[0].toolName).toBe('test_tool')
    })

    it('should handle realistic streaming scenario with small chunks', () => {
      const state = createStreamParserState()
      const allChunks: string[] = []
      const allToolCalls: any[] = []

      // Simulate streaming in small chunks like a real LLM would
      const fullText = `<think>
Thinking about the task...
</think>

<codebuff_tool_call>
{"cb_tool_name": "propose_str_replace", "path": "test.ts"}
</codebuff_tool_call>`

      // Stream in ~10 char chunks
      for (let i = 0; i < fullText.length; i += 10) {
        const chunk = fullText.slice(i, i + 10)
        const result = parseStreamChunk(chunk, state)
        allChunks.push(result.filteredText)
        allToolCalls.push(...result.toolCalls)
      }

      const combinedText = allChunks.join('')
      expect(combinedText).toBe('<think>\nThinking about the task...\n</think>\n\n')
      expect(allToolCalls).toHaveLength(1)
      expect(allToolCalls[0].toolName).toBe('propose_str_replace')
      expect(allToolCalls[0].input.path).toBe('test.ts')
    })

    it('should handle end tag split across chunks', () => {
      const state = createStreamParserState()
      const allChunks: string[] = []
      const allToolCalls: any[] = []

      // Send start tag and content
      let result = parseStreamChunk('<codebuff_tool_call>\n{"cb_tool_name": "test"}\n</', state)
      allChunks.push(result.filteredText)
      allToolCalls.push(...result.toolCalls)

      // Send rest of end tag
      result = parseStreamChunk('codebuff_tool_call>', state)
      allChunks.push(result.filteredText)
      allToolCalls.push(...result.toolCalls)

      expect(allToolCalls).toHaveLength(1)
      expect(allToolCalls[0].toolName).toBe('test')
    })

    it('should handle tiny chunks (1-2 chars at a time)', () => {
      const state = createStreamParserState()
      const allChunks: string[] = []
      const allToolCalls: any[] = []

      const fullText = `Hi<codebuff_tool_call>
{"cb_tool_name": "x"}
</codebuff_tool_call>Bye`

      // Stream 2 chars at a time
      for (let i = 0; i < fullText.length; i += 2) {
        const chunk = fullText.slice(i, i + 2)
        const result = parseStreamChunk(chunk, state)
        allChunks.push(result.filteredText)
        allToolCalls.push(...result.toolCalls)
      }

      const combinedText = allChunks.join('')
      expect(combinedText).toBe('HiBye')
      expect(allToolCalls).toHaveLength(1)
      expect(allToolCalls[0].toolName).toBe('x')
    })

    it('emits the tool call on the chunk that completes the end tag, wherever the stream splits', () => {
      const fullText =
        'Before <codebuff_tool_call>{"cb_tool_name": "x", "n": 1}</codebuff_tool_call> after'
      const endOfCall = fullText.indexOf(' after')

      for (let split = 0; split <= fullText.length; split++) {
        const state = createStreamParserState()
        const first = parseStreamChunk(fullText.slice(0, split), state)
        const second = parseStreamChunk(fullText.slice(split), state)

        expect(first.filteredText + second.filteredText).toBe('Before  after')
        const calls = split < endOfCall ? second.toolCalls : first.toolCalls
        expect(calls).toEqual([{ toolName: 'x', input: { n: 1 } }])
        expect([...first.toolCalls, ...second.toolCalls]).toHaveLength(1)
      }
    })

    it('extracts consecutive tool calls streamed across chunk boundaries', () => {
      const fullText =
        '<codebuff_tool_call>{"cb_tool_name": "a"}</codebuff_tool_call>mid<codebuff_tool_call>{"cb_tool_name": "b"}</codebuff_tool_call>end'

      for (let size = 1; size <= 24; size++) {
        const { text, toolCalls } = streamInChunks(fullText, size)
        expect(text).toBe('midend')
        expect(toolCalls.map((call) => call.toolName)).toEqual(['a', 'b'])
      }
    })

    it('keeps start tags and partial end tags that appear inside a tool call body', () => {
      const body = 'see <codebuff_tool_call> and </codebuff_tool_cal and </'
      const fullText = `<codebuff_tool_call>${JSON.stringify({ cb_tool_name: 'x', body })}</codebuff_tool_call>`

      for (let size = 1; size <= 24; size++) {
        expect(streamInChunks(fullText, size).toolCalls).toEqual([
          { toolName: 'x', input: { body } },
        ])
      }
    })

    it('keeps a 100 KB tool call body intact when streamed in 4-character chunks', () => {
      const content = 'const x = "<y>"\n'.repeat(6_400)
      const fullText = `<codebuff_tool_call>${JSON.stringify({ cb_tool_name: 'write_file', content })}</codebuff_tool_call>`

      expect(streamInChunks(fullText, 4).toolCalls).toEqual([
        { toolName: 'write_file', input: { content } },
      ])
    })
  })
})

function streamInChunks(fullText: string, size: number) {
  const state = createStreamParserState()
  let text = ''
  const toolCalls: ParsedToolCall[] = []
  for (let i = 0; i < fullText.length; i += size) {
    const result = parseStreamChunk(fullText.slice(i, i + size), state)
    text += result.filteredText
    toolCalls.push(...result.toolCalls)
  }
  return { text, toolCalls }
}