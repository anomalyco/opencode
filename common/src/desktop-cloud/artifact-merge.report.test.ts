import { describe, expect, test } from 'bun:test'

import { bigBodies } from './__tests__/merge-big-bodies'
import { ARTIFACT_MERGE_BUDGET_MS, ARTIFACT_MERGE_MAX_BYTES, mergeArtifact, mergeArtifactBodies, type ArtifactMergeReport } from './artifact-merge'
import { mergeText } from './artifact-merge-text'
import { remapSheetAnchor } from './artifact-merge-units'
import { carryDocBlockIds, docBlockIds } from './artifact-kinds/doc-block-ids'
import { applyDocBodyEdit } from './artifact-kinds/doc-blocks'
import { joinDocSuggestions, splitDocSuggestions } from './artifact-kinds/doc-suggestions'
import { deleteLines, insertLines } from './artifact-kinds/sheet-structure'

import type { Workbook } from './artifact-kinds/sheet'
import type { ArtifactKind } from './artifacts'

// The detailed merge's contract beyond the shared vectors: whole-body conflicts are never a
// silent fallback, a resolver settles each class in one call, a doc block merged inside keeps its
// id, sheet anchors follow the same remap as cells, and two 1 MiB bodies merge within budget.

const whole = (report: ArtifactMergeReport) => {
  if (report.ok) throw new Error('expected a whole-body conflict')
  expect(report.whole).toBe(true)
  expect(report.conflicts).toHaveLength(1)
  return report.conflicts[0]!
}

describe('whole-body conflicts say so, with a reason', () => {
  const book = JSON.stringify({ version: 1, title: 'B', tabs: [{ id: 't', name: 'T', cells: { A1: { v: 1 } } }] })
  const edited = book.replace('"v":1', '"v":2')

  test('an unparseable side', () => {
    const conflict = whole(mergeArtifact('sheet', book, '{"version":', edited))
    expect(conflict).toMatchObject({ key: 'body', class: 'whole_body', scope: 'whole_body', reason: 'unparseable', settleable: true })
    expect(conflict.mine).toBe('{"version":')
  })

  test('a bare side does not settle it in mergeArtifact; naming `body` (or the plain API) does', () => {
    expect(mergeArtifact('sheet', book, '{"version":', edited, { resolve: 'mine' }).ok).toBe(false)
    expect(mergeArtifact('sheet', book, '{"version":', edited, { resolve: { body: 'theirs' } })).toMatchObject({ ok: true, body: edited })
    expect(mergeArtifactBodies('sheet', book, '{"version":', edited, { resolve: 'theirs' })).toMatchObject({ ok: true, body: edited })
  })

  test('a side over the size cap', () => {
    const huge = 'x'.repeat(ARTIFACT_MERGE_MAX_BYTES + 1)
    expect(whole(mergeArtifact('doc', 'a\n', huge, 'b\n')).reason).toBe('too_large')
  })

  test('a doc too large to align, even between anchors', () => {
    const doc = (prefix: string) => `${Array.from({ length: 2100 }, (_, i) => `${prefix} ${i}.`).join('\n\n')}\n`
    expect(whole(mergeArtifact('doc', doc('Base'), doc('Mine'), doc('Theirs'))).reason).toBe('too_large')
  })

  test('a merge past its budget', () => {
    const { base, mine, theirs } = bigBodies('sheet')
    expect(whole(mergeArtifact('sheet', base, mine, theirs, { budgetMs: 0 })).reason).toBe('over_budget')
  })

  test('a design tree that cannot be flattened', () => {
    const design = (text: string) => JSON.stringify({ version: 1, title: 'S', boards: [{ id: 'b', title: 'B', root: { id: 'r', type: 'frame', children: [{ id: 'x', type: 'text', text }] } }] })
    const broken = JSON.stringify({ version: 1, title: 'S', boards: [{ id: 'b', title: 'B', root: { id: 'r', type: 'frame', children: [{ id: 'r', type: 'text' }] } }] })
    expect(whole(mergeArtifact('design', design('a'), broken, design('b'))).reason).toBe('unkeyable')
  })
})

describe('a resolver settles each class by its own rule, in one call', () => {
  const deck = (texts: Record<string, string | null>) =>
    JSON.stringify({
      version: 1,
      title: 'D',
      slides: [{ id: 's', title: 'S', elements: Object.entries(texts).flatMap(([id, text]) => (text === null ? [] : [{ id, type: 'text', text }])) }],
    })
  const base = deck({ a: 'A', b: 'B' })
  const mine = deck({ a: 'A mine', b: null })
  const theirs = deck({ a: 'A theirs', b: 'B theirs' })

  test('later save wins a competing replacement; the edit wins delete versus edit', () => {
    const seen: string[] = []
    const report = mergeArtifact('slides', base, mine, theirs, {
      authors: { mine: 'person', theirs: 'person' },
      resolve: (conflict) => {
        seen.push(`${conflict.key} ${conflict.class}`)
        if (conflict.class === 'delete_vs_edit') return conflict.mine === undefined ? 'theirs' : 'mine'
        return conflict.class === 'whole_body' ? null : 'mine'
      },
    })
    expect(seen).toEqual(['slides/s/elements/a competing_replacement', 'slides/s/elements/b delete_vs_edit'])
    if (!report.ok) throw new Error('expected a merge')
    expect(JSON.parse(report.body).slides[0].elements).toEqual([
      { id: 'a', type: 'text', text: 'A mine' },
      { id: 'b', type: 'text', text: 'B theirs' },
    ])
    expect(report.resolved.map((u) => [u.key, u.class, u.side])).toEqual([
      ['slides/s/elements/a', 'competing_replacement', 'mine'],
      ['slides/s/elements/b', 'delete_vs_edit', 'theirs'],
    ])
    expect(report.authors).toEqual({ mine: 'person', theirs: 'person' })
  })

  test('a unit the resolver leaves stays a conflict, with each side value', () => {
    const report = mergeArtifact('slides', base, mine, theirs, { resolve: (conflict) => (conflict.class === 'delete_vs_edit' ? 'theirs' : null) })
    if (report.ok) throw new Error('expected a conflict')
    expect(report.whole).toBe(false)
    expect(report.conflicts).toEqual([
      {
        key: 'slides/s/elements/a',
        label: 'a text box on slide 1 (S)',
        class: 'competing_replacement',
        scope: 'unit',
        settleable: true,
        base: { id: 'a', type: 'text', text: 'A' },
        mine: { id: 'a', type: 'text', text: 'A mine' },
        theirs: { id: 'a', type: 'text', text: 'A theirs' },
      },
    ])
    expect(report.resolved.map((u) => u.key)).toEqual(['slides/s/elements/b'])
  })
})

describe('doc: two edits inside one block', () => {
  const base = '# Notes\n\nThe quick brown fox jumps over the lazy dog.\n\nTail.\n'
  // Each side edits as the editor does: the block's id is carried in the sidecar.
  const edit = (from: string, to: string) => {
    const index = 1
    const blocks = base.trim().split('\n\n')
    const after = blocks[index]!.replace(from, to)
    const next = applyDocBodyEdit(base, { index, before: blocks[index]!, after })!
    const records = carryDocBlockIds(base, [], { index, before: blocks[index]!, after }, next)!
    return joinDocSuggestions(next, records)
  }
  const ids = (body: string) => {
    const split = splitDocSuggestions(body)
    return docBlockIds(split.content, split.suggestions)
  }

  test('merge on the text; the block keeps its id', () => {
    const report = mergeArtifact('doc', base, edit('quick', 'swift'), edit('lazy', 'sleepy'))
    if (!report.ok) throw new Error(report.conflicts.map((c) => c.label).join())
    expect(splitDocSuggestions(report.body).content).toBe('# Notes\n\nThe swift brown fox jumps over the sleepy dog.\n\nTail.\n')
    expect(ids(report.body)[1]).toBe(ids(base)[1])
    expect(report.merged).toEqual([{ key: 'blocks/1-2', label: 'block 2 ("The quick brown fox jumps over the lazy …")', class: 'disjoint', blockIds: [ids(base)[1]!] }])
  })

  test('overlapping ranges conflict, valued as the block on each side', () => {
    const report = mergeArtifact('doc', base, edit('quick', 'swift'), edit('quick brown', 'red'))
    if (report.ok) throw new Error('expected a conflict')
    expect(report.conflicts[0]).toMatchObject({
      key: 'blocks/1-2',
      class: 'competing_replacement',
      base: 'The quick brown fox jumps over the lazy dog.',
      mine: 'The swift brown fox jumps over the lazy dog.',
      theirs: 'The red fox jumps over the lazy dog.',
      blockIds: [ids(base)[1]],
    })
  })
})

describe('text merge', () => {
  test('edits to different words land; edits that overlap or touch conflict', () => {
    expect(mergeText('one two three', 'one 2 three', 'one two 3')).toEqual({ ok: true, text: 'one 2 3' })
    expect(mergeText('one two three', 'one 2 three', 'one two 3!')).toEqual({ ok: true, text: 'one 2 3!' })
    expect(mergeText('one two', 'one two!', 'one 2')).toEqual({ ok: false, ranges: [[4, 7]] })
    expect(mergeText('one two', 'one 2', 'one deux')).toEqual({ ok: false, ranges: [[4, 7]] })
  })

  test('Han text merges character by character', () => {
    expect(mergeText('我们今天去公园', '他们今天去公园', '我们明天去公园')).toEqual({ ok: true, text: '他们明天去公园' })
  })
})

describe('sheet anchors follow the same remap as cells', () => {
  const book: Workbook = {
    version: 1,
    title: 'B',
    tabs: [{ id: 't', name: 'T', cells: { A1: { v: 'a' }, A2: { v: 'b' }, A3: { v: 'c' }, A4: { v: 'd' }, B1: { v: 1 } } }],
  } as Workbook
  const mine = insertLines(structuredClone(book), 't', 'row', 1, 1)
  const theirs = deleteLines(structuredClone(book), 't', 'row', 2, 1)

  test('the line edit that loses is undone for anchors too', () => {
    const report = mergeArtifact('sheet', JSON.stringify(book), JSON.stringify(mine), JSON.stringify(theirs), { resolve: { 't:lines': 'theirs', 'tabs/t:lines': 'theirs' } })
    if (!report.ok) throw new Error(report.conflicts.map((c) => c.key).join())
    const merged = JSON.parse(report.body) as Workbook
    expect(merged.tabs[0]!.cells.A3).toEqual({ v: 'd' })
    // Mine's A5 is base's A4 ("d"), now at A3; mine's inserted row is gone; theirs' anchors stand.
    expect(remapSheetAnchor({ tabId: 't', range: 'A5' }, report.anchors!.mine)).toEqual({ tabId: 't', range: 'A3' })
    expect(remapSheetAnchor({ tabId: 't', range: 'A2' }, report.anchors!.mine)).toBeNull()
    expect(remapSheetAnchor({ tabId: 't', range: 'A3' }, report.anchors!.theirs)).toEqual({ tabId: 't', range: 'A3' })
    expect(remapSheetAnchor({ tabId: 't', range: 'A1:A4' }, report.anchors!.base)).toEqual({ tabId: 't', range: 'A1:A3' })
  })

  test('a side that changed nothing still gets the other side\'s line edits for its anchors', () => {
    const above = insertLines(structuredClone(book), 't', 'row', 0, 1)
    for (const [m, t] of [[book, above], [above, book]] as const) {
      const report = mergeArtifact('sheet', JSON.stringify(book), JSON.stringify(m), JSON.stringify(t))
      if (!report.ok) throw new Error(report.conflicts.map((c) => c.key).join())
      const unchanged = m === book ? report.anchors!.mine : report.anchors!.theirs
      expect(remapSheetAnchor({ tabId: 't', range: 'A2' }, unchanged)).toEqual({ tabId: 't', range: 'A3' })
    }
  })
})

describe(`cost bound: two 1 MiB bodies merge within ${ARTIFACT_MERGE_BUDGET_MS} ms`, () => {
  for (const kind of ['doc', 'sheet', 'slides', 'whiteboard', 'data', 'design', 'pdf', 'video'] as ArtifactKind[]) {
    test(
      kind,
      () => {
        const { base, mine, theirs } = bigBodies(kind)
        // The best of three runs after a warm-up, so a busy machine's spike does not decide it.
        mergeArtifact(kind, base, mine, theirs, { budgetMs: 60_000 })
        const runs = [0, 1, 2].map(() => {
          const started = performance.now()
          const report = mergeArtifact(kind, base, mine, theirs, { budgetMs: 60_000 })
          return { report, ms: performance.now() - started }
        })
        const ms = Math.min(...runs.map((run) => run.ms))
        console.log(`merge ${kind} ${(Math.max(mine.length, theirs.length) / 1024 / 1024).toFixed(2)} MiB: ${ms.toFixed(0)} ms`)
        expect(ms).toBeLessThan(ARTIFACT_MERGE_BUDGET_MS)
        // A clean merge, or unit conflicts (a PDF mark is one unit), never whole-body.
        const report = runs[0]!.report
        expect(report.ok || !report.whole).toBe(true)
      },
      60_000,
    )
  }

  test('a 1 MiB doc edited all over merges exactly (unique blocks anchor the alignment)', () => {
    const { base, mine, theirs } = bigBodies('doc')
    const report = mergeArtifact('doc', base, mine, theirs)
    if (!report.ok) throw new Error('expected a merge')
    const [b, m, t] = [base, mine, theirs].map((body) => body.trim().split('\n\n'))
    const want = b.map((block, i) => (m[i] !== block ? (t[i] !== block ? m[i]!.replace(/\.$/, '!') : m[i]) : t[i]))
    expect(splitDocSuggestions(report.body).content.trim().split('\n\n')).toEqual(want as string[])
  }, 60_000)
})
