import { describe, expect, it } from 'bun:test'

import { withoutUnicodePropertyPatterns } from '../json-schema-unicode-patterns'

describe('withoutUnicodePropertyPatterns', () => {
  it('drops a Unicode property pattern and keeps a portable one', () => {
    const schema = {
      type: 'object',
      properties: {
        reason: {
          type: 'string',
          maxLength: 300,
          pattern: '^[^\\p{Cc}\\p{Cf}\\p{Zl}\\p{Zp}]+$',
        },
        glob: { type: 'string', pattern: '^[a-z*./]+$' },
      },
    }
    expect(withoutUnicodePropertyPatterns(schema)).toEqual({
      type: 'object',
      properties: {
        reason: { type: 'string', maxLength: 300 },
        glob: { type: 'string', pattern: '^[a-z*./]+$' },
      },
    })
  })

  it('keeps a property named pattern and pattern values inside data keywords', () => {
    const schema = {
      type: 'object',
      properties: {
        pattern: { type: 'string', description: 'a grep pattern' },
        opts: {
          type: 'object',
          default: { pattern: '\\p{L}+' },
          anyOf: [{ type: 'string', pattern: '\\P{Lu}' }],
        },
      },
    }
    expect(withoutUnicodePropertyPatterns(schema)).toEqual({
      type: 'object',
      properties: {
        pattern: { type: 'string', description: 'a grep pattern' },
        opts: {
          type: 'object',
          default: { pattern: '\\p{L}+' },
          anyOf: [{ type: 'string' }],
        },
      },
    })
  })

  it('returns the same object when nothing changes', () => {
    const schema = { type: 'object', properties: { a: { pattern: '^x$' } } }
    expect(withoutUnicodePropertyPatterns(schema)).toBe(schema)
  })
})
