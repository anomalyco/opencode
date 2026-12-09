import { describe, expect, test } from 'bun:test'

import {
  runTerminalCommandNoAttributionDescription,
  runTerminalCommandParams,
} from '../run-terminal-command'

// A run that commits in someone else's repository must not add our trailer.
const ATTRIBUTION_MARKERS = [
  'Co-Authored-By',
  'noreply@codebuff.com',
  'Generated with Codebuff',
  '🤖',
]

describe('run_terminal_command commit attribution', () => {
  test('the default adds the trailer', () => {
    for (const marker of ATTRIBUTION_MARKERS)
      expect(runTerminalCommandParams.description).toContain(marker)
  })

  test('the suppressed variant has no trailer', () => {
    for (const marker of ATTRIBUTION_MARKERS)
      expect(runTerminalCommandNoAttributionDescription).not.toContain(marker)
  })
})
