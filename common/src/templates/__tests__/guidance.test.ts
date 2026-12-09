import { describe, expect, test } from 'bun:test'
import { FREEBUFF_API_TEMPLATE_GUIDANCE, templatesGuidance } from '../guidance'

describe('starter template context', () => {
  test('a selected template is named by id, and only an AI template carries the API key rules', () => {
    for (const runtime of ['desktop', 'cloud'] as const) {
      for (const mode of ['build', 'plan'] as const) {
        const crm = templatesGuidance(mode, runtime, { id: 'crm', name: 'CRM' })
        expect(crm).toContain('"crm"')
        expect(crm).not.toContain(FREEBUFF_API_TEMPLATE_GUIDANCE)
        expect(templatesGuidance(mode, runtime, { id: 'ai-chat', name: 'AI chat' })).toContain(FREEBUFF_API_TEMPLATE_GUIDANCE)
      }
    }
  })
})
