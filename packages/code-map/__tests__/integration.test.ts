import { describe, it, expect, afterAll } from 'bun:test'

import { getLanguageConfig, setWasmDir } from '../src/languages'

// The parser, query and language live on the shared language-table entry.
// A second file of the same language must reuse that entry, not load wasm again.
describe('getLanguageConfig', () => {
  afterAll(() => {
    setWasmDir('')
  })

  it('reuses one loaded config for every file of the same language', async () => {
    const first = await getLanguageConfig('file1.js')
    const second = await getLanguageConfig('file2.js')

    expect(first).toBeDefined()
    expect(second).toBe(first)
    expect(first?.parser).toBe(second?.parser)
    expect(first?.query).toBe(second?.query)
    expect(first?.language).toBe(second?.language)
  })
})
