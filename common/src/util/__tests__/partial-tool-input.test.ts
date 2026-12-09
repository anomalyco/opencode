import { describe, expect, test } from 'bun:test'

import {
  formatPartialToolInput,
  parsePartialToolInput,
} from '../partial-tool-input'

describe('parsePartialToolInput', () => {
  test('every prefix of a write_file call parses, and the content only grows', () => {
    const full = JSON.stringify({
      path: 'src/a.ts',
      content: 'const a = "x\\\\y"\n\tconst b = é\n',
      instructions: ['one', 'two'],
      overwrite: true,
    })
    let content = ''
    for (let end = 0; end <= full.length; end++) {
      const input = parsePartialToolInput(full.slice(0, end))
      if (end > 0) expect(input).toBeDefined()
      const next = input?.content
      if (typeof next === 'string') {
        expect(next.startsWith(content)).toBe(true)
        content = next
      }
    }
    expect(parsePartialToolInput(full)).toEqual(JSON.parse(full))
  })

  test('a string value still being written is kept; a key still being written is not', () => {
    expect(parsePartialToolInput('{"path":"src/a.ts","content":"line 1\\nli')).toEqual({
      path: 'src/a.ts',
      content: 'line 1\nli',
    })
    expect(parsePartialToolInput('{"path":"src/a.ts","cont')).toEqual({
      path: 'src/a.ts',
    })
    expect(parsePartialToolInput('{"path":"src/a.ts","content":')).toEqual({
      path: 'src/a.ts',
    })
  })

  test('an escape cut in half is dropped rather than misread', () => {
    expect(parsePartialToolInput('{"c":"a\\')).toEqual({ c: 'a' })
    expect(parsePartialToolInput('{"c":"a\\u00')).toEqual({ c: 'a' })
    expect(parsePartialToolInput('{"c":"a\\u00e9b')).toEqual({ c: 'aéb' })
  })

  test('arguments that are not an object give nothing', () => {
    expect(parsePartialToolInput('')).toBeUndefined()
    expect(parsePartialToolInput('["a"')).toBeUndefined()
    expect(parsePartialToolInput('not json')).toBeUndefined()
  })
})

describe('formatPartialToolInput', () => {
  test('shows string fields as written, newlines included', () => {
    expect(
      formatPartialToolInput('{"path":"a.ts","content":"x\\ny","n":2,'),
    ).toBe('path: a.ts\ncontent: x\ny\nn: 2')
  })
})
