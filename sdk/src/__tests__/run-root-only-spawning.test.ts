/**
 * `RunOptions.rootOnlySpawning` is an access control a hosted chat relies on,
 * and `run()` forwards its options to the agent runtime one by one: an option
 * left out of that hand-off is silently off. The runtime's own enforcement is
 * tested in packages/agent-runtime (root-only-spawning.test.ts).
 */
import * as mainPromptModule from '@codebuff/agent-runtime/main-prompt'
import { getInitialSessionState } from '@codebuff/common/types/session-state'
import { getStubProjectFileContext } from '@codebuff/common/util/file'
import { afterEach, describe, expect, it, mock, spyOn } from 'bun:test'

import { CodebuffClient } from '../client'
import * as databaseModule from '../impl/database'

function stubRuntime(): { rootOnlySpawning: unknown[] } {
  const seen = { rootOnlySpawning: [] as unknown[] }
  spyOn(databaseModule, 'getUserInfoFromApiKey').mockResolvedValue({
    id: 'user-123',
    email: 'test@example.com',
    name: null,
    discord_id: null,
    stripe_customer_id: null,
    banned: false,
    created_at: new Date('2024-01-01T00:00:00Z'),
  })
  spyOn(databaseModule, 'fetchAgentFromDatabase').mockResolvedValue(null)
  spyOn(databaseModule, 'startAgentRun').mockResolvedValue('run-1')
  spyOn(databaseModule, 'finishAgentRun').mockResolvedValue(undefined)
  spyOn(databaseModule, 'addAgentStep').mockResolvedValue('step-1')
  spyOn(mainPromptModule, 'callMainPrompt').mockImplementation(
    async (params: Parameters<typeof mainPromptModule.callMainPrompt>[0]) => {
      seen.rootOnlySpawning.push(params.rootOnlySpawning)
      const sessionState = getInitialSessionState(getStubProjectFileContext())
      await params.sendAction({
        action: {
          type: 'prompt-response',
          promptId: params.promptId,
          sessionState,
          output: { type: 'lastMessage', value: [] },
        },
      })
      return {
        sessionState,
        output: { type: 'lastMessage' as const, value: [] },
      }
    },
  )
  return seen
}

describe('RunOptions.rootOnlySpawning', () => {
  afterEach(() => {
    mock.restore()
  })

  it('reaches the agent runtime when set, and is off for a run that does not set it', async () => {
    const seen = stubRuntime()
    const client = new CodebuffClient({ apiKey: 'test-key' })
    await client.run({ agent: 'base2', prompt: 'hi', rootOnlySpawning: true })
    await client.run({ agent: 'base2', prompt: 'hi' })
    expect(seen.rootOnlySpawning).toEqual([true, undefined])
  })
})
