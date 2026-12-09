import { describe, expect, test } from 'bun:test'

import { isAgentTurnAgent, readTaskCheck } from '../agent-turn-kpis'

describe('readTaskCheck', () => {
  test('reads the one-word answer, however it is dressed', () => {
    expect(readTaskCheck('yes')).toBe('yes')
    expect(readTaskCheck('No.')).toBe('no')
    expect(readTaskCheck('  Undecided\n')).toBe('undecided')
    expect(readTaskCheck('Answer: yes')).toBe('yes')
    expect(readTaskCheck('<think>maybe no</think>yes')).toBe('yes')
  })

  test('a reply that is not one answer is no answer', () => {
    expect(readTaskCheck('')).toBeNull()
    expect(readTaskCheck('yes or no')).toBeNull()
    expect(readTaskCheck('maybe')).toBeNull()
    expect(
      readTaskCheck('Yes, the agent delivered everything the user asked for.'),
    ).toBeNull()
  })
})

test('isAgentTurnAgent counts root agents, not the ones beside a turn', () => {
  expect(isAgentTurnAgent('base3-free-catalog')).toBe(true)
  expect(isAgentTurnAgent('codebuff/base2-free@1.0.0')).toBe(true)
  expect(isAgentTurnAgent('freebuff-desktop-autorun')).toBe(false)
  expect(isAgentTurnAgent('freebuff-project-understanding')).toBe(false)
  expect(isAgentTurnAgent('file-picker')).toBe(false)
})
