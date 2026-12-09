import { describe, expect, test } from 'bun:test'

import { maskEmails } from '../mask-emails'

// The regex `maskEmails` replaces; its output is the contract.
const EMAIL = /[\w.+-]+@[\w-]+(?:\.[\w-]+)+/g

/** A small deterministic generator, so a failure reproduces. */
function rng(seed: number) {
  let s = seed >>> 0
  return () => {
    s = (Math.imul(s, 1664525) + 1013904223) >>> 0
    return s / 2 ** 32
  }
}

describe('maskEmails', () => {
  test('masks addresses like the regex', () => {
    for (const text of [
      'mail alice@example.com or bob.smith+tag@mail.example.co.uk today',
      'a@b.c+d@e.f',
      'trailing dot a@b.c. and dash a@b-c.d-e',
      'no domain dot a@b, no local @b.c, lone @',
      'x@y.z@w.v',
      '...@a.b',
      'é@a.b ñame@a.b',
    ]) {
      expect(maskEmails(text, '<email>')).toBe(text.replace(EMAIL, '<email>'))
    }
  })

  test('returns the same string when there is nothing to mask', () => {
    const text = 'nothing here at all'
    expect(maskEmails(text, '<email>')).toBe(text)
  })

  test('gives the regex output on 20,000 random strings', () => {
    const next = rng(20261207)
    const alphabet = ['a', 'Z', '0', '_', '.', '+', '-', '@', ' ', '\n', 'é', '/', 'b', '.']
    for (let n = 0; n < 20_000; n++) {
      const length = Math.floor(next() * 40)
      let text = ''
      for (let k = 0; k < length; k++) {
        text += alphabet[Math.floor(next() * alphabet.length)]
      }
      expect(maskEmails(text, '<email>')).toBe(text.replace(EMAIL, '<email>'))
    }
  })

  test('a megabyte run with no address takes milliseconds', () => {
    // The regex takes minutes on each of these.
    for (const text of [
      'a'.repeat(1 << 20),
      'a.'.repeat(1 << 19),
      'Ab9+'.repeat(1 << 18),
      `x@${'a'.repeat(1 << 20)}`,
      'a@'.repeat(1 << 19),
    ]) {
      const started = performance.now()
      maskEmails(text, '<email>')
      expect(performance.now() - started).toBeLessThan(2_000)
    }
  })
})
