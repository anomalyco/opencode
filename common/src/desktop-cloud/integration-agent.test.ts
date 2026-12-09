import { describe, expect, test } from 'bun:test'

import { INTEGRATION_TOOLS, integrationsPrompt } from './integration-agent'

import type { IntegrationConnection } from './integrations'

const gmail: IntegrationConnection = {
  app: { slug: 'gmail', name: 'Gmail', logo: 'https://freebuff.com/api/integrations/logo/gmail' },
  accounts: [{ id: 'a', handle: 'gmail_red-castle', label: 'sam@example.com', connectedAt: '2026-10-01T00:00:00Z' }],
}

describe('integrationsPrompt', () => {
  test('offers an app before a task is impossible without it, in both states', () => {
    for (const prompt of [integrationsPrompt([]), integrationsPrompt([gmail])]) {
      expect(prompt).toContain(INTEGRATION_TOOLS.connect)
      expect(prompt).not.toContain('This chat is for everyday work')
    }
  })

  test('chat mode leans towards offering', () => {
    const offer = 'When the user asks about an app that is not connected, offer it.'
    expect(integrationsPrompt([], { chatMode: true })).toContain(offer)
    expect(integrationsPrompt([gmail], { chatMode: true })).toContain(offer)
    expect(integrationsPrompt([gmail])).not.toContain(offer)
  })

  test("a CLI's helper command names the connect step", () => {
    const names = {
      search: 'freebuff integrations search',
      schemas: 'freebuff integrations schemas',
      run: 'freebuff integrations run',
      connect: 'freebuff integrations connect',
    }
    const prompt = integrationsPrompt([], { names })
    expect(prompt).toContain('freebuff integrations connect')
    expect(prompt).not.toContain(INTEGRATION_TOOLS.connect)
  })
})
