import { describe, expect, test } from 'bun:test'

import { applyDocBodyEdit, docBlockHash, docBlockKind, docBodyLayout, docBodySources } from './doc-blocks'
import { docBlockIds } from './doc-block-ids'
import { applyDocOp, applyDocOps, docAgentOutline, DOC_OP_NAMES } from './doc-ops'
import {
  isSuggestionBlock,
  joinDocSuggestions,
  parseSuggestionLine,
  resolveDocSuggestions,
  splitDocSuggestions,
  suggestionLine,
  type DocSuggestionRecord,
} from './doc-suggestions'
import { splitBlocks, tabMarker } from './doc-tabs'

const NOW = '2026-11-16T10:00:00.000Z'
const hash = (body: string, index: number) => docBlockHash(docBodySources(body)[index])
/**
 * The body as a reader sees it: an edit's block-id records (doc-block-ids.ts) are left out, so
 * these assertions are about the text. The id tests live in doc-block-ids.test.ts.
 */
const visible = (body: string) => {
  const split = splitDocSuggestions(body)
  return joinDocSuggestions(split.content, split.suggestions.filter((record) => record.kind !== 'id'))
}
const ok = (result: ReturnType<typeof applyDocOp>) => {
  if (!result.ok) throw new Error(result.error)
  return visible(result.body)
}

describe('doc body layout', () => {
  test('splits like the editor: blank lines, fences whole, CRLF read as LF', () => {
    const body = 'One\r\n\r\n```ts\r\na\r\n\r\nb\r\n```\r\n\r\n- x\r\n- y\r\n'
    expect(docBodySources(body)).toEqual(['One', '```ts\na\n\nb\n```', '- x\n- y'])
    expect(docBodySources(body)).toEqual(splitBlocks(body))
  })

  test('an edit keeps every other byte, CRLF and a BOM included', () => {
    const body = '﻿Intro\r\n\r\n\r\nMiddle  \r\n\r\nEnd\r\n'
    const next = applyDocBodyEdit(body, { index: 1, before: 'Middle  ', after: 'Changed\nTwice' })
    expect(next).toBe('﻿Intro\r\n\r\n\r\nChanged\r\nTwice\r\n\r\nEnd\r\n')
    expect(applyDocBodyEdit(body, { index: 1, before: 'stale', after: 'x' })).toBeNull()
  })

  test('insert, remove and move splice raw bytes', () => {
    const body = 'A\n\nB\n\nC\n'
    expect(applyDocBodyEdit(body, { index: 3, span: 0, before: '', after: 'D' })).toBe('A\n\nB\n\nC\n\nD\n')
    expect(applyDocBodyEdit(body, { index: 0, span: 0, before: '', after: 'Z' })).toBe('Z\n\nA\n\nB\n\nC\n')
    expect(applyDocBodyEdit(body, { index: 1, before: 'B', after: '' })).toBe('A\n\nC\n')
    expect(applyDocBodyEdit(body, { index: 0, before: 'A', after: 'A', moveTo: 2 })).toBe('B\n\nC\n\nA\n')
    expect(applyDocBodyEdit('', { index: 0, span: 0, before: '', after: 'First' })).toBe('First')
  })

  test('block kinds for the outline', () => {
    expect(docBlockKind('## Goal')).toBe('heading')
    expect(docBlockKind('> [!NOTE]\n> Hi')).toBe('callout')
    expect(docBlockKind('```chart\n{}\n```')).toBe('chart')
    expect(docBlockKind('| a | b |\n| --- | --- |\n| 1 | 2 |')).toBe('table')
    expect(docBlockKind('- [ ] task')).toBe('tasks')
    expect(docBlockKind('[^1]: A note')).toBe('footnote')
    expect(docBlockKind(tabMarker('Notes'))).toBe('tab')
  })
})

describe('doc suggestions sidecar', () => {
  const record: DocSuggestionRecord = { id: 'sg-1', kind: 'replace', before: 'Old “quoted” line', after: 'New line ✓', hint: 1, by: 'Freebuff' }

  test('a line round-trips any text and is a plain Markdown comment', () => {
    const line = suggestionLine(record)
    expect(line).toMatch(/^\[\/\/\]: # "fb-suggestion: [A-Za-z0-9_-]+"$/)
    expect(parseSuggestionLine(line)).toEqual(record)
    expect(parseSuggestionLine('[//]: # "fb-suggestion: !!!"')).toBeNull()
    expect(isSuggestionBlock(line)).toBe(true)
    expect(isSuggestionBlock(tabMarker('Notes'))).toBe(false)
  })

  test('split and join are an exact round trip of the content', () => {
    for (const content of ['Intro\n\nOld “quoted” line\n', 'A\r\n\r\nB\r\n', '', 'No newline']) {
      const body = joinDocSuggestions(content, [record])
      const split = splitDocSuggestions(body)
      expect(split.content).toBe(content)
      expect(split.suggestions).toEqual([record])
      // The sidecar is the last block, so content block indices do not move.
      expect(docBodySources(body).slice(0, docBodySources(content).length)).toEqual(docBodySources(content))
    }
    expect(joinDocSuggestions('Same', [])).toBe('Same')
  })

  test('accepting applies the change and drops the record in one body; rejecting only drops it', () => {
    const body = joinDocSuggestions('Intro\n\nOld “quoted” line\n\nEnd\n', [record])
    const accepted = resolveDocSuggestions(body, ['sg-1'], 'accept')
    expect({ ...accepted, body: visible(accepted.body) }).toEqual({ body: 'Intro\n\nNew line ✓\n\nEnd\n', applied: ['sg-1'], stale: [] })
    // The accepted paragraph is the same paragraph: it keeps its id.
    expect(docBlockIds(splitDocSuggestions(accepted.body).content, splitDocSuggestions(accepted.body).suggestions)[1]).toBe(`b-${docBlockHash('Old “quoted” line')}`)
    const rejected = resolveDocSuggestions(body, ['sg-1'], 'reject')
    expect(rejected.body).toBe('Intro\n\nOld “quoted” line\n\nEnd\n')
  })

  test('a suggestion whose block changed is dropped as stale', () => {
    const body = joinDocSuggestions('Intro\n\nSomething else\n', [record])
    expect(resolveDocSuggestions(body, ['sg-1'], 'accept')).toEqual({ body: 'Intro\n\nSomething else\n', applied: [], stale: ['sg-1'] })
  })

  test('an insertion lands after its anchor block, or at the top', () => {
    const insert: DocSuggestionRecord = { id: 'sg-2', kind: 'insert', anchor: 'Intro', after: 'Added' }
    const top: DocSuggestionRecord = { id: 'sg-3', kind: 'insert', anchor: '', after: 'Top' }
    const body = joinDocSuggestions('Intro\n\nEnd\n', [insert, top])
    expect(resolveDocSuggestions(body, ['sg-2', 'sg-3'], 'accept').body).toBe('Top\n\nIntro\n\nAdded\n\nEnd\n')
  })
})

describe('doc patch ops', () => {
  const body = `## Goal\n\nShip the page.\n\n## Risks\n\nNone yet.\n\n${tabMarker('Notes')}\n\nA note.\n`

  test('replace_block and type replaceBlock are the same edit', () => {
    const shipped = body.replace('Ship the page.', 'Ship it today.')
    const snake = applyDocOps(body, [{ op: 'replace_block', block: 1, markdown: 'Ship it today.' }])
    const typed = applyDocOps(body, [{ type: 'replaceBlock', block: 1, markdown: 'Ship it today.' }])
    if (!snake.ok) throw new Error(snake.error)
    if (!typed.ok) throw new Error(typed.error)
    expect(visible(snake.body)).toBe(shipped)
    expect(visible(typed.body)).toBe(shipped)
    expect(applyDocOps(body, [{ op: 'explodeBlock', block: 1, markdown: 'x' }]).ok).toBe(false)
  })

  test('replaceBlock keeps every other byte; the hash is optional and a wrong one still refuses', () => {
    const shipped = body.replace('Ship the page.', 'Ship it **today**.')
    expect(ok(applyDocOp(body, { op: 'replaceBlock', block: 1, markdown: 'Ship it **today**.' }))).toBe(shipped)
    expect(ok(applyDocOp(body, { op: 'replaceBlock', block: '1', hash: hash(body, 1), markdown: 'Ship it **today**.' }))).toBe(shipped)
    expect(applyDocOp(body, { op: 'replaceBlock', block: 1, hash: 'nope', markdown: 'x' })).toMatchObject({
      ok: false,
      error: expect.stringMatching(/^guard_mismatch:/),
    })
    const next = ok(applyDocOp(body, { op: 'replaceBlock', block: 1, hash: hash(body, 1), markdown: 'Ship it **today**.' }))
    expect(next).toBe(shipped)
  })

  test('insertAfterHeading goes to the end of the section (or right under it)', () => {
    const end = ok(applyDocOp(body, { op: 'insertAfterHeading', heading: 'Goal', markdown: '- step' }))
    expect(docBodySources(end).slice(0, 4)).toEqual(['## Goal', 'Ship the page.', '- step', '## Risks'])
    const start = ok(applyDocOp(body, { op: 'insertAfterHeading', heading: 'risks', at: 'start', markdown: 'First' }))
    expect(docBodySources(start)[3]).toBe('First')
    expect(applyDocOp(body, { op: 'insertAfterHeading', heading: 'Nope', markdown: 'x' })).toMatchObject({ ok: false })
  })

  test('appendToTab and setTab address a tab by id or name', () => {
    const appended = ok(applyDocOp(body, { op: 'appendToTab', tab: 'tab-1', markdown: 'Last of tab 1' }))
    expect(docBodySources(appended)[4]).toBe('Last of tab 1')
    const set = ok(applyDocOp(body, { op: 'setTab', tab: 'Notes', markdown: 'Fresh\n\nNotes' }))
    expect(set).toBe(body.replace('A note.', 'Fresh\n\nNotes'))
  })

  test('tab ops reuse the editor’s tab rules', () => {
    const added = ok(applyDocOp(body, { op: 'addTab', name: 'Launch', markdown: 'Day one' }))
    expect(docBodySources(added).slice(-2)).toEqual([tabMarker('Launch'), 'Day one'])
    const renamed = ok(applyDocOp(body, { op: 'renameTab', tab: 'notes', name: 'Log' }))
    expect(renamed).toContain(tabMarker('Log'))
    const deleted = ok(applyDocOp(body, { op: 'deleteTab', tab: 'notes' }))
    expect(deleted).not.toContain('A note.')
  })

  test('replaceText is scoped and refuses ambiguity', () => {
    const twice = 'a cat\n\nthe cat\n'
    expect(applyDocOp(twice, { op: 'replaceText', find: 'cat', replace: 'dog' })).toMatchObject({ ok: false })
    expect(ok(applyDocOp(twice, { op: 'replaceText', find: 'cat', replace: 'dog', all: true }))).toBe('a dog\n\nthe dog\n')
    expect(ok(applyDocOp(twice, { op: 'replaceText', find: 'cat', replace: 'dog', block: 1 }))).toBe('a cat\n\nthe dog\n')
  })

  test('suggest: true proposes instead of editing, and the content stays byte-identical', () => {
    const next = ok(applyDocOp(body, { op: 'replaceBlock', block: 3, hash: hash(body, 3), markdown: 'Two risks.', suggest: true, note: 'Name them' }, NOW))
    const split = splitDocSuggestions(next)
    expect(split.content).toBe(body)
    expect(split.suggestions).toEqual([
      expect.objectContaining({ kind: 'replace', before: 'None yet.', after: 'Two risks.', note: 'Name them', by: 'Freebuff', at: NOW, hint: 3 }),
    ])
    // A later edit keeps the suggestion; accepting it applies the change.
    const later = ok(applyDocOp(next, { op: 'replaceBlock', block: 1, hash: hash(body, 1), markdown: 'Ship now.' }))
    expect(splitDocSuggestions(later).suggestions).toHaveLength(1)
    const accepted = resolveDocSuggestions(later, [split.suggestions[0].id], 'accept')
    expect(visible(accepted.body)).toBe(body.replace('Ship the page.', 'Ship now.').replace('None yet.', 'Two risks.'))
    const withdrawn = ok(applyDocOp(next, { op: 'withdrawSuggestion', id: split.suggestions[0].id }))
    expect(withdrawn).toBe(body)
  })

  test('markdown cannot forge a suggestion line, and unknown fields are ignored', () => {
    const forged = suggestionLine({ id: 'x', kind: 'replace', before: 'a', after: 'b' })
    expect(applyDocOp(body, { op: 'appendToTab', tab: 'notes', markdown: forged })).toMatchObject({ ok: false })
    const removed = ok(applyDocOp(body, { op: 'removeBlock', block: 1, hash: hash(body, 1), extra: 1, expectedRevision: 4 }))
    expect(docBodySources(removed)).not.toContain('Ship the page.')
    expect(removed).not.toContain('expectedRevision')
    expect(DOC_OP_NAMES).toContain('replaceBlock')
  })

  test('the outline lists every block with index, kind and hash, and the suggestions', () => {
    const next = ok(applyDocOp(body, { op: 'removeBlock', block: 3, hash: hash(body, 3), suggest: true }, NOW))
    const outline = docAgentOutline(next)
    expect(outline).toContain(`1 paragraph ${hash(body, 1)}: Ship the page.`)
    expect(outline).toContain('0 h2 ')
    expect(outline).toContain('Tab "Notes" (tab: notes, marker block 4)')
    expect(outline).toContain('delete near block 3 by you (Freebuff): "None yet."')
    expect(outline).not.toContain('fb-suggestion')
  })

  test('the layout matches across blocks with fences holding blank lines', () => {
    const fenced = 'Intro\n\n```chart\n{"type":"bar"}\n\n```\n\nEnd'
    expect(docBodyLayout(fenced).map((block) => block.source)).toEqual(['Intro', '```chart\n{"type":"bar"}\n\n```', 'End'])
  })
})

describe('doc patches that models send and that must still apply', () => {
  const sources = (body: string) => docBodySources(splitDocSuggestions(body).content)

  test('a copied outline hash, an empty hash and a block id in the hash field still name the block', () => {
    const body = 'Alpha\n\nBeta\n'
    const hash = docBlockHash('Beta')
    for (const given of [`${hash}:`, '', null, `b-${hash}`]) {
      const next = applyDocOp(body, { op: 'replaceBlock', block: 1, hash: given, markdown: 'Beta 2' })
      expect(next.ok, JSON.stringify(given)).toBe(true)
      if (next.ok) expect(sources(next.body)[1]).toBe('Beta 2')
    }
  })

  test('an unclosed fence becomes a whole code block and leaves the next paragraph', () => {
    const body = 'Line one.\nLine two.\n\nEnd\n'
    const next = ok(applyDocOp(body, { op: 'replaceBlock', block: 0, hash: docBlockHash('Line one.\nLine two.'), markdown: '```js\nconst a = 1' }))
    expect(sources(next)).toEqual(['```js\nconst a = 1\n```', 'End'])
    const closed = ok(applyDocOp(body, { op: 'replaceBlock', block: 0, hash: docBlockHash('Line one.\nLine two.'), markdown: '```js\nconst a = 1\n```' }))
    expect(sources(closed)[0]).toBe('```js\nconst a = 1\n```')
    const list = '- a\n- b\n- c\n\nNext\n'
    const split = ok(applyDocOp(list, {
      op: 'replaceText',
      block: 0,
      hash: docBlockHash('- a\n- b\n- c'),
      find: '- b',
      replace: '- b\n\n```\ncode',
    }))
    expect(sources(split)).toEqual(['- a\n- b', '```\ncode\n```', '- c', 'Next'])
  })

  test('later ops in one patch may keep the hash from the read, including after an insert shifts indexes', () => {
    const body = '## Goal\n\nShip the page.\n\n## Risks\n'
    const goal = docBlockHash('## Goal')
    const ship = docBlockHash('Ship the page.')
    const risks = docBlockHash('## Risks')
    const edited = applyDocOps(body, [
      { op: 'replaceBlock', block: 1, hash: ship, markdown: 'Ship it today.' },
      { op: 'replaceText', block: 1, hash: ship, find: 'today', replace: 'Monday' },
      { op: 'insertAfterBlock', block: 0, hash: goal, markdown: 'Now' },
      { op: 'replaceBlock', block: 2, hash: risks, markdown: '## Dangers' },
    ])
    expect(edited.ok).toBe(true)
    if (!edited.ok) return
    expect(sources(edited.body)).toEqual(['## Goal', 'Now', 'Ship it Monday.', '## Dangers'])
  })

  test('a table cell op reuses the table hash from before the row insert in the same patch', () => {
    const table = '| A | B |\n| --- | --- |\n| 1 | 2 |'
    const body = `Intro\n\n${table}\n`
    const hash = docBlockHash(table)
    const next = applyDocOps(body, [
      { op: 'insertTableRow', block: 1, hash, cells: ['3', '4'] },
      { op: 'setTableCell', block: 1, hash, row: 2, column: 0, text: '9' },
    ])
    expect(next.ok).toBe(true)
    if (!next.ok) return
    expect(sources(next.body)[1]).toContain('| 9 | 4 |')
    expect(sources(next.body)[0]).toBe('Intro')
  })

  test('an id from the outline still addresses a block an earlier index op rewrote', () => {
    const body = 'Alpha\n\nBeta\n'
    const hash = docBlockHash('Beta')
    const next = applyDocOps(body, [
      { op: 'replaceBlock', block: 1, hash, markdown: 'Beta 2' },
      { op: 'replaceText', id: `b-${hash}`, hash, find: '2', replace: '3' },
    ])
    expect(next.ok).toBe(true)
    if (!next.ok) return
    expect(sources(next.body)).toEqual(['Alpha', 'Beta 3'])
  })

  test('a hash that matches no block in the patch is still a conflict, and one failure keeps the doc', () => {
    const body = 'Alpha\n\nBeta\n'
    const raced = 'Alpha\n\nChanged by someone else\n'
    const conflict = applyDocOps(raced, [{ op: 'replaceBlock', block: 1, hash: docBlockHash('Beta'), markdown: 'Mine' }])
    expect(conflict).toMatchObject({ ok: false, error: expect.stringMatching(/^guard_mismatch:/), index: 0 })

    const stale = applyDocOps(body, [
      { op: 'replaceBlock', block: 0, hash: docBlockHash('Alpha'), markdown: 'Alpha 2' },
      { op: 'replaceBlock', block: 1, hash: 'stale', markdown: 'x' },
    ])
    expect(stale).toMatchObject({ ok: false, index: 1, error: expect.stringMatching(/^guard_mismatch:/) })
    expect(applyDocOp(body, { op: 'replaceBlock', block: 9, hash: 'missing', markdown: 'x' })).toMatchObject({
      ok: false,
      error: expect.stringMatching(/^not_found:/),
    })
    const ambiguous = 'Same\n\nOther\n\nSame\n'
    const same = docBlockHash('Same')
    expect(applyDocOps(ambiguous, [{ op: 'replaceBlock', block: 1, hash: same, markdown: 'Nope' }])).toMatchObject({
      ok: false,
      error: expect.stringMatching(/^guard_mismatch:/),
    })
  })

  test('outline tokens, a whole-number float, a block id, and a unique hash edit that block', () => {
    const body = 'Alpha\n\nBeta\n\nGamma\n'
    const beta = docBlockHash('Beta')
    const shapes: Array<Record<string, unknown>> = [
      { block: '1' },
      { block: '1:' },
      { block: '[1]' },
      { block: '#1' },
      { block: '1.0' },
      { block: 1 + 1e-10 },
      { block: `b-${beta}` },
      { hash: beta },
    ]
    for (const shape of shapes) {
      const next = applyDocOp(body, { op: 'replaceBlock', ...shape, markdown: 'Beta 2' })
      expect(next.ok, JSON.stringify(shape)).toBe(true)
      if (next.ok) expect(sources(next.body)).toEqual(['Alpha', 'Beta 2', 'Gamma'])
    }
  })

  test('a block that is not an index still refuses, and a wrong hash on a real block is a guard mismatch', () => {
    const body = 'Alpha\n\nBeta\n'
    for (const block of ['second', 1.5, { n: 1 }, null]) {
      expect(applyDocOp(body, { op: 'replaceBlock', block, markdown: 'x' })).toMatchObject({
        ok: false,
        error: expect.stringMatching(/^bad_op:/),
      })
    }
    expect(applyDocOp(body, { op: 'replaceBlock', block: '1:', hash: 'not-this-block', markdown: 'x' })).toMatchObject({
      ok: false,
      error: expect.stringMatching(/^guard_mismatch:/),
    })
    const same = docBlockHash('Same')
    expect(applyDocOp('Same\n\nSame\n', { op: 'replaceBlock', hash: same, markdown: 'x' })).toMatchObject({
      ok: false,
      error: expect.stringMatching(/^guard_mismatch:/),
    })
  })

  test('replaceText falls back to one doc-wide match and refuses an ambiguous one', () => {
    const unique = 'Alpha stays.\n\nShip the page.\n'
    expect(ok(applyDocOp(unique, { op: 'replaceText', block: 0, find: 'Ship the page.', replace: 'Shipped.' }))).toBe(
      'Alpha stays.\n\nShipped.\n',
    )
    const ambiguous = 'a cat\n\nnope\n\nthe cat\n'
    const refused = applyDocOp(ambiguous, { op: 'replaceText', block: 1, find: 'cat', replace: 'dog' })
    expect(refused.ok).toBe(false)
    if (!refused.ok) expect(refused.error.startsWith('find_ambiguous:')).toBe(true)
    const widened = applyDocOp('No match here.\n\ncat one\n\ncat two\n', {
      op: 'replaceText',
      block: 0,
      find: 'cat',
      replace: 'dog',
      all: true,
    })
    expect(widened.ok).toBe(false)
    if (!widened.ok) expect(widened.error.startsWith('find_ambiguous:')).toBe(true)
    const missed = applyDocOp('Ship the page tomorrow.\n\nUnrelated notes.\n', {
      op: 'replaceText',
      block: 1,
      find: 'Ship the page tomorow',
      replace: 'x',
    })
    expect(missed.ok).toBe(false)
    if (!missed.ok) {
      expect(missed.error.startsWith('find_none:')).toBe(true)
      expect(missed.error.includes('Nearest block 0: "Ship the page tomorrow."')).toBe(true)
    }
  })
})

describe('replaceText whitespace-flexible fallback (COD-2244)', () => {
  const content = (body: string) => docBodySources(splitDocSuggestions(body).content)
  const wrapped =
    'Intro\n\nRevenue grew 12% to **$4.2M** in Q3, ahead of the $3.9M plan. The\ngrowth came mostly from Enterprise.\n\nEnd\n'
  const chartDoc =
    '```chart\n{\n  "type": "bar",\n  "data": [\n    {\n      "q": "Q3",\n      "rev": 4.2\n    }\n  ]\n}\n```\n\nEnd\n'

  test('a find that differs only by a soft line break applies when it matches once', () => {
    const r = applyDocOps(wrapped, [
      { op: 'replaceText', find: 'The growth came mostly from Enterprise.', replace: 'The growth came mostly from SMB.' },
    ])
    expect(r.ok).toBe(true)
    if (r.ok) {
      expect(r.body).toContain('SMB.')
      expect(r.body).toContain('$3.9M plan.')
      expect(content(r.body)[0]).toBe('Intro')
      expect(content(r.body).at(-1)).toBe('End')
    }
  })

  test('a compact find on a pretty-printed chart fence applies when it matches once', () => {
    const r = applyDocOps(chartDoc, [
      { op: 'replaceText', find: '{ "q": "Q3", "rev": 4.2 }', replace: '{ "q": "Q3", "rev": 4.8 }' },
    ])
    expect(r.ok).toBe(true)
    if (r.ok) {
      expect(r.body).toContain('"rev": 4.8')
      expect(content(r.body).at(-1)).toBe('End')
    }
  })

  test('an exact match still wins, several whitespace matches refuse unless all or nth, and a stale hash refuses', () => {
    const mixed = 'A b c\n\nA b\nc\n'
    const exact = applyDocOps(mixed, [{ op: 'replaceText', find: 'A b c', replace: 'X' }])
    expect(exact.ok).toBe(true)
    if (exact.ok) expect(content(exact.body)).toEqual(['X', 'A b\nc'])
    // An exact copy exists, so all stays on exact text and does not also rewrite the wrapped twin.
    const exactAll = applyDocOps(mixed, [{ op: 'replaceText', find: 'A b c', replace: 'X', all: true }])
    expect(exactAll.ok).toBe(true)
    if (exactAll.ok) expect(content(exactAll.body)).toEqual(['X', 'A b\nc'])

    const twice = 'A b\nc\n\nA  b\nc\n'
    const refused = applyDocOps(twice, [{ op: 'replaceText', find: 'A b c', replace: 'X' }])
    expect(refused.ok).toBe(false)
    if (!refused.ok) {
      expect(refused.error).toStartWith('find_ambiguous:')
      expect(refused.error).toContain('spaces and line breaks')
    }
    const all = applyDocOps(twice, [{ op: 'replaceText', find: 'A b c', replace: 'X', all: true }])
    expect(all.ok).toBe(true)
    if (all.ok) expect(content(all.body)).toEqual(['X', 'X'])
    const oneBlock = applyDocOps('A b\nc then A  b\nc\n', [{ op: 'replaceText', find: 'A b c', replace: 'Z', all: true }])
    expect(oneBlock.ok).toBe(true)
    if (oneBlock.ok) expect(content(oneBlock.body)).toEqual(['Z then Z'])
    const second = applyDocOps(twice, [{ op: 'replaceText', find: 'A b c', replace: 'X', nth: 2 }])
    expect(second.ok).toBe(true)
    if (second.ok) expect(content(second.body)).toEqual(['A b\nc', 'X'])
    // all does not widen off a named block that does not hold the text.
    const widened = applyDocOps('Nope.\n\nA b\nc\n\nA  b\nc\n', [
      { op: 'replaceText', block: 0, find: 'A b c', replace: 'X', all: true },
    ])
    expect(widened.ok).toBe(false)
    if (!widened.ok) expect(widened.error).toStartWith('find_ambiguous:')

    const hashed = 'A b\nc\n\nEnd\n'
    const source = content(hashed)[0] ?? ''
    const stale = applyDocOps(hashed, [{ op: 'replaceText', block: 0, hash: 'stale', find: 'A b c', replace: 'X' }])
    expect(stale.ok).toBe(false)
    if (!stale.ok) expect(stale.error).toStartWith('guard_mismatch:')
    const fresh = applyDocOps(hashed, [
      { op: 'replaceText', block: 0, hash: docBlockHash(source), find: 'A b c', replace: 'X' },
    ])
    expect(fresh.ok).toBe(true)
    if (fresh.ok) {
      expect(content(fresh.body)[0]).toBe('X')
      expect(content(fresh.body).at(-1)).toBe('End')
    }
  })

  test('words that are not adjacent, or that sit in two blocks, never match', () => {
    const r = applyDocOps(wrapped, [{ op: 'replaceText', find: 'The Enterprise', replace: 'X' }])
    expect(r.ok).toBe(false)
    if (!r.ok) expect(r.error).toStartWith('find_none:')
    const spanned = applyDocOps('The growth\n\ncame from Enterprise.\n', [
      { op: 'replaceText', find: 'The growth came from Enterprise.', replace: 'X' },
    ])
    expect(spanned.ok).toBe(false)
    if (!spanned.ok) expect(spanned.error).toStartWith('find_none:')
  })
})
