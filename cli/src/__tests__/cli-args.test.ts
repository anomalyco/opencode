import { describe, test, expect } from 'bun:test'

import { parseArgs } from '../cli-args'

describe('CLI Argument Parsing', () => {
  test('accepts login as a command, not an unexpected argument', () => {
    const result = parseArgs({
      argv: ['node', 'freebuff', 'login'],
      version: '1.0.0',
    })

    expect(result.command).toBe('login')
  })

  test('allows cwd before the login command', () => {
    const result = parseArgs({
      argv: ['node', 'freebuff', '--cwd', '/tmp', 'login'],
      version: '1.0.0',
    })

    expect(result.cwd).toBe('/tmp')
    expect(result.command).toBe('login')
  })

  test('allows cwd after the login command', () => {
    const result = parseArgs({
      argv: ['node', 'freebuff', 'login', '--cwd', '/tmp'],
      version: '1.0.0',
    })

    expect(result.cwd).toBe('/tmp')
    expect(result.command).toBe('login')
  })

  test('parses --trust-agents and defaults it to false', () => {
    expect(
      parseArgs({
        argv: ['node', 'freebuff', '--trust-agents'],
        version: '1.0.0',
      }).trustAgents,
    ).toBe(true)
    expect(
      parseArgs({
        argv: ['node', 'freebuff'],
        version: '1.0.0',
      }).trustAgents,
    ).toBe(false)
  })

  test('parses --continue with and without a conversation id', () => {
    const bare = parseArgs({
      argv: ['node', 'freebuff', '--continue'],
      version: '1.0.0',
    })
    expect(bare.continue).toBe(true)
    expect(bare.continueId).toBeNull()

    const withId = parseArgs({
      argv: ['node', 'freebuff', '--continue', 'abc123'],
      version: '1.0.0',
    })
    expect(withId.continue).toBe(true)
    expect(withId.continueId).toBe('abc123')
  })
})
