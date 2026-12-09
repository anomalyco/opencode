import path from 'path'

import { describe, expect, test } from 'bun:test'

import {
  getSuggestedFilename,
  isInsideDir,
  SESSIONS_DIR,
  toSafeSegment,
} from '../session-paths'

import type { SessionData } from '../types'

const withSession = (session: unknown) =>
  ({ sessionInfo: { session } }) as unknown as SessionData

describe('getSuggestedFilename', () => {
  test('a crafted session name in session-info.yaml stays in its session folder', () => {
    const sessionsDir = path.resolve(SESSIONS_DIR)
    for (const session of [
      '../../../../tmp/x',
      '..',
      '/etc/cron.d/x',
      'a\\..\\..\\b',
      'tui-test-1733-42-7',
      42,
      { nested: '../x' },
      undefined,
    ]) {
      const output = path.resolve(getSuggestedFilename(withSession(session)))
      expect(isInsideDir(output, sessionsDir)).toBe(true)
      expect(path.dirname(path.dirname(output))).toBe(sessionsDir)
    }
  })
})

describe('toSafeSegment', () => {
  test('keeps an ordinary name and reduces a path to one safe segment', () => {
    expect(toSafeSegment('tui-test-1733-42-7')).toBe('tui-test-1733-42-7')
    expect(toSafeSegment('../../../../tmp/x')).toBe('x')
    expect(toSafeSegment('a b:c')).toBe('a_b_c')
  })

  test('falls back when no usable segment is left', () => {
    for (const name of ['', '.', '..', '../..', '/', null, undefined]) {
      expect(toSafeSegment(name)).toBe('session')
    }
  })
})

describe('isInsideDir', () => {
  test('accepts only paths strictly below the directory', () => {
    expect(isInsideDir('/a/b/c.gif', '/a/b')).toBe(true)
    expect(isInsideDir('/a/b/..c/d.gif', '/a/b')).toBe(true)
    expect(isInsideDir('/a/b', '/a/b')).toBe(false)
    expect(isInsideDir('/a/bc/d.gif', '/a/b')).toBe(false)
    expect(isInsideDir('/a/b/../c.gif', '/a/b')).toBe(false)
    expect(isInsideDir('/tmp/x.gif', '/a/b')).toBe(false)
  })
})
