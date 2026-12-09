import { expect, test } from 'bun:test'
import { carryDocBlockIds, docBlockIds, docBlockIdWriteRefusal, pairDocBlocks, pruneBlockIds, settleDocAgentWrite } from './doc-block-ids'
import { applyDocBodyEdit, docBlockHash, docBodyLayout } from './doc-blocks'
import { mergeArtifactBodies } from '../artifact-merge'
import { applyDocOp } from './doc-ops'
import { joinDocSuggestions, parseSuggestionLine, resolveDocSuggestions, splitDocSuggestions, suggestionLine } from './doc-suggestions'

const ids = (body: string) => {
  const split = splitDocSuggestions(body)
  return docBlockIds(split.content, split.suggestions)
}
const apply = (body: string, op: Record<string, unknown>) => {
  const result = applyDocOp(body, op)
  if (!result.ok) throw new Error(result.error)
  return result.body
}

// Rewriting to identical text must never move a later edit onto the other paragraph.
test('an id follows its paragraph when a rewrite duplicates another paragraph', () => {
  const original = 'Alpha\n\nBeta\n'
  const [alpha, beta] = ids(original)
  const duplicate = apply(original, { op: 'replaceBlock', id: beta, hash: docBlockHash('Beta'), markdown: 'Alpha' })
  expect(ids(duplicate)).toEqual([alpha, beta])
  const changed = apply(duplicate, { op: 'replaceBlock', id: beta, hash: docBlockHash('Alpha'), markdown: 'Changed' })
  expect(splitDocSuggestions(changed).content).toBe('Alpha\n\nChanged\n')
  expect(ids(changed)).toEqual([alpha, beta])
})

test('inserting and moving identical paragraphs preserves the old identities', () => {
  const original = 'Alpha\n\nAlpha\n\nBeta\n'
  const originalIds = ids(original)
  const inserted = apply(original, { op: 'insertAfterBlock', block: -1, markdown: 'Alpha' })
  expect(ids(inserted).slice(1)).toEqual(originalIds)
  expect(new Set(ids(inserted)).size).toBe(4)
  const moved = apply(inserted, { op: 'moveBlock', id: originalIds[1], hash: docBlockHash('Alpha'), to: 0 })
  expect(ids(moved)[0]).toBe(originalIds[1])
  const changed = apply(moved, { op: 'replaceBlock', id: originalIds[0], hash: docBlockHash('Alpha'), markdown: 'First original' })
  expect(splitDocSuggestions(changed).content).toBe('Alpha\n\nAlpha\n\nFirst original\n\nBeta\n')
  const removed = apply(changed, { op: 'removeBlock', id: originalIds[1], hash: docBlockHash('Alpha') })
  expect(ids(removed)).not.toContain(originalIds[1])
  expect(ids(removed)).toContain(originalIds[0])
})

test('the editor and suggestion acceptance carry a kept id into a duplicate', () => {
  const original = 'Alpha\n\nBeta\n'
  const beta = ids(original)[1]
  const kept = apply(original, { op: 'replaceBlock', id: beta, hash: docBlockHash('Beta'), markdown: 'Gamma' })
  const split = splitDocSuggestions(kept)
  const edit = { index: 1, before: 'Gamma', after: 'Alpha' }
  const next = applyDocBodyEdit(split.content, edit)!
  expect(docBlockIds(next, carryDocBlockIds(split.content, split.suggestions, edit, next)!)[1]).toBe(beta)
  const proposed = joinDocSuggestions(split.content, [...split.suggestions, { id: 'sg-test', kind: 'replace', before: 'Gamma', after: 'Alpha', hint: 1 }])
  const accepted = resolveDocSuggestions(proposed, ['sg-test'], 'accept')
  expect(ids(accepted.body)[1]).toBe(beta)
  expect(splitDocSuggestions(accepted.body).content).toBe('Alpha\n\nAlpha\n')
})

test('legacy id records remain deterministic and invalid occurrences never retarget', () => {
  const hash = docBlockHash('Alpha')
  expect(docBlockIds('Alpha\n\nAlpha', [{ id: 'b-legacy', kind: 'id', hash }])).toEqual(['b-legacy', `b-${hash}`])
  const invalid = { id: `b-${hash}`, kind: 'id' as const, hash, occurrence: 3 }
  expect(docBlockIds('Alpha', [invalid])).not.toContain(invalid.id)
  expect(pruneBlockIds('Alpha', [invalid])).toEqual([])
  expect(parseSuggestionLine(suggestionLine({ ...invalid, occurrence: -1 }))).toBeNull()
  const explicit = { id: 'b-later', kind: 'id' as const, hash, occurrence: 1 }
  expect(parseSuggestionLine(suggestionLine(explicit))).toEqual(explicit)
})

test('concurrent duplicate insertions require a decision before an id can be retargeted', () => {
  const initial = 'Alpha\n\nBeta\n\nEnd\n'
  const beta = ids(initial)[1]
  const base = apply(initial, { op: 'replaceBlock', id: beta, hash: docBlockHash('Beta'), markdown: 'Alpha' })
  const mine = apply(base, { op: 'replaceBlock', block: 2, hash: docBlockHash('End'), markdown: 'Finished' })
  const theirs = 'Alpha\n\n' + base
  expect(mergeArtifactBodies('doc', base, mine, theirs)).toMatchObject({ ok: false })
  const deletedDuplicate = base.replace('Alpha\n\n', '')
  expect(mergeArtifactBodies('doc', base, mine, deletedDuplicate)).toMatchObject({ ok: false })
})

test('raw writes refuse uncertain retained duplicate identities, while unrelated edits remain valid', () => {
  const initial = 'Alpha\n\nBeta\n\nEnd\n'
  const tracked = apply(initial, { op: 'replaceBlock', id: ids(initial)[1], hash: docBlockHash('Beta'), markdown: 'Alpha' })
  expect(docBlockIdWriteRefusal(tracked, 'Alpha\n\n' + tracked)).toContain('duplicate paragraphs')
  expect(docBlockIdWriteRefusal(tracked, tracked.replace('End', 'Finished'))).toBeNull()
})

test('an unclosed fence is completed to a whole block and does not swallow its neighbours', () => {
  const body = 'Alpha\n\nBeta\n\nEnd\n'
  const edit = { index: 0, before: 'Alpha', after: '```' }
  const next = applyDocBodyEdit(body, edit)!
  // The raw splice still merges the rest of the doc into the fence, so ids must not follow it.
  expect(carryDocBlockIds(body, [], edit, next)).toBeNull()
  const applied = apply(body, { op: 'replaceBlock', block: 0, hash: docBlockHash('Alpha'), markdown: '```' })
  expect(docBodyLayout(splitDocSuggestions(applied).content).map((block) => block.source)).toEqual(['```\n```', 'Beta', 'End'])
  expect(ids(applied)).toContain(`b-${docBlockHash('Beta')}`)
  expect(ids(applied)).toContain(`b-${docBlockHash('End')}`)
})

test('completing a fence does not reassign the surrounding blocks', () => {
  const code = '```js\none\n\ntwo\n\nthree\n```'
  const body = ['Alpha', code, 'End'].join('\n\n')
  const edit = { index: 0, before: 'Alpha', after: '```' }
  const next = applyDocBodyEdit(body, edit)!
  expect(docBodyLayout(next).length).toBe(docBodyLayout(body).length)
  expect(carryDocBlockIds(body, [], edit, next)).toBeNull()
  const applied = apply(body, { op: 'replaceBlock', block: 0, hash: docBlockHash('Alpha'), markdown: '```' })
  expect(docBodyLayout(splitDocSuggestions(applied).content).map((block) => block.source)).toEqual(['```\n```', code, 'End'])
  expect(ids(applied)).toContain(`b-${docBlockHash(code)}`)
  expect(ids(applied)).toContain(`b-${docBlockHash('End')}`)
})

test('a full markdown rewrite that drops a unique paragraph id is saved with that id restored', () => {
  const hash = docBlockHash('Tracked.')
  const stored = joinDocSuggestions('Intro.\n\nTracked.\n', [{ id: `b-${hash}`, kind: 'id', hash }])
  const settled = settleDocAgentWrite(stored, 'Introduction.\n\nTracked.\n')
  expect(settled.ok).toBe(true)
  if (!settled.ok) return
  expect(splitDocSuggestions(settled.body).content).toBe('Introduction.\n\nTracked.\n')
  expect(ids(settled.body)).toContain(`b-${hash}`)
  expect(docBlockIdWriteRefusal(stored, splitDocSuggestions(stored).content)).toContain('reuse a paragraph identity')
})

test('a full rewrite of a duplicated paragraph is refused and names the patch', () => {
  const hash = docBlockHash('Alpha')
  const stored = joinDocSuggestions('Alpha\n\nAlpha\n', [
    { id: `b-${hash}`, kind: 'id', hash },
    { id: `b-${hash}.1`, kind: 'id', hash, occurrence: 1 },
  ])
  const settled = settleDocAgentWrite(stored, 'Alpha\n\nChanged\n')
  expect(settled.ok).toBe(false)
  if (settled.ok) return
  expect(settled.error.startsWith('block_id_refusal:')).toBe(true)
  expect(settled.error).toContain('replaceBlock')
  expect(settled.error).toContain('setTab')
  expect(settled.error).toContain('not body or json')
  expect(settled.error).toContain('Do not send the full body')
})

// Removing a moved duplicate's records must not reassign its ID to the other copy.
test('raw writes cannot drop retained records and reuse duplicate identities', () => {
  const initial = 'Alpha\n\nAlpha\n'
  const moved = apply(initial, { op: 'moveBlock', id: ids(initial)[1], hash: docBlockHash('Alpha'), to: 0 })
  expect(docBlockIdWriteRefusal(moved, splitDocSuggestions(moved).content)).toContain('reuse a paragraph identity')
})

// ---- ids that survive text edits (COD-2074)

/** One block edit made the way the editor makes it: splice, carry ids, rejoin the sidecar. */
const edit = (body: string, change: { index: number; before?: string; after: string; span?: number; moveTo?: number }) => {
  const split = splitDocSuggestions(body)
  const sources = docBodyLayout(split.content).map((block) => block.source)
  const span = change.span ?? 1
  const full = { ...change, before: change.before ?? (span === 0 ? '' : sources.slice(change.index, change.index + span).join('\n\n')) }
  const next = applyDocBodyEdit(split.content, full)
  if (next === null) throw new Error('edit did not apply')
  const records = carryDocBlockIds(split.content, split.suggestions, full, next)
  if (records === null) throw new Error('ids not carried')
  return joinDocSuggestions(next, records)
}

test('an old body without a sidecar reads ids from its text and round-trips unchanged', () => {
  const old = '# Plan\r\n\r\nShip it.\r\n\r\nShip it.\r\n'
  const split = splitDocSuggestions(old)
  expect(split.suggestions).toEqual([])
  expect(joinDocSuggestions(split.content, split.suggestions)).toBe(old)
  expect(ids(old)).toEqual([`b-${docBlockHash('# Plan')}`, `b-${docBlockHash('Ship it.')}`, `b-${docBlockHash('Ship it.')}.1`])
  // An edit undone, or a move and back, leaves no sidecar behind.
  expect(edit(edit(old, { index: 0, after: '# Launch plan' }), { index: 0, after: '# Plan' })).toBe(old)
  const top = edit(old, { index: 0, after: '# Plan', moveTo: 2 })
  expect(edit(top, { index: 2, after: '# Plan', moveTo: 0 })).toBe(old)
})

test('editing a block keeps its id, every time, and the other blocks keep theirs', () => {
  const body = 'Alpha\n\nBeta\n\nGamma\n'
  const before = ids(body)
  const once = edit(body, { index: 1, after: 'Beta, edited' })
  expect(splitDocSuggestions(once).content).toBe('Alpha\n\nBeta, edited\n\nGamma\n')
  expect(ids(once)).toEqual(before)
  const twice = edit(once, { index: 1, after: 'Beta, edited again' })
  expect(ids(twice)).toEqual(before)
  // Only the edited block needs a record.
  expect(splitDocSuggestions(twice).suggestions).toEqual([{ id: before[1], kind: 'id', hash: docBlockHash('Beta, edited again') }])
})

test('a split keeps the id on its first part and mints the rest; a merge keeps the first block id', () => {
  const body = 'Alpha\n\nBeta one. Beta two.\n\nGamma\n'
  const [alpha, beta, gamma] = ids(body)
  const split = edit(body, { index: 1, after: 'Beta one.\n\nBeta two.' })
  expect(ids(split)).toEqual([alpha, beta, `b-${docBlockHash('Beta two.')}`, gamma])
  const merged = edit(split, { index: 1, span: 2, after: 'Beta one, Beta two.' })
  expect(ids(merged)).toEqual([alpha, beta, gamma])
  // A paste that keeps a block's text keeps that block's id, wherever it lands in the paste.
  const pasted = edit(body, { index: 1, after: 'Pasted above\n\nBeta one. Beta two.' })
  expect(ids(pasted)).toEqual([alpha, `b-${docBlockHash('Pasted above')}`, beta, gamma])
})

test('a reorder moves ids with their blocks, edited or not', () => {
  const body = 'Alpha\n\nBeta\n\nGamma\n'
  const [alpha, beta, gamma] = ids(body)
  const edited = edit(body, { index: 0, after: 'Alpha, edited' })
  const moved = edit(edited, { index: 0, after: 'Alpha, edited', moveTo: 2 })
  expect(splitDocSuggestions(moved).content).toBe('Beta\n\nGamma\n\nAlpha, edited\n')
  expect(ids(moved)).toEqual([beta, gamma, alpha])
  // A new paragraph whose text is an edited block's old text gets an id of its own.
  const again = edit(moved, { index: 0, span: 0, after: 'Alpha' })
  expect(ids(again)).toEqual([`b-${docBlockHash('Alpha')}.1`, beta, gamma, alpha])
})

test('pairDocBlocks: same text first, then by position', () => {
  expect(pairDocBlocks(['a', 'b'], ['a', 'x', 'b'])).toEqual([0, undefined, 1])
  expect(pairDocBlocks(['a', 'b', 'c'], ['a2', 'c'])).toEqual([0, 2])
  expect(pairDocBlocks(['a'], ['a1', 'a2'])).toEqual([0, undefined])
  expect(pairDocBlocks([], ['x'])).toEqual([undefined])
})

test('comment anchors and suggestions keep resolving after an edit', () => {
  const body = 'Intro\n\nTarget paragraph\n\nEnd\n'
  const target = ids(body)[1]
  const proposed = joinDocSuggestions(body, [{ id: 'sg-1', kind: 'replace', before: 'End', after: 'The end', hint: 2 }])
  const edited = edit(proposed, { index: 1, after: 'Target paragraph, reworded' })
  // A comment anchored by id finds the reworded paragraph; the suggestion still applies.
  expect(ids(edited).indexOf(target)).toBe(1)
  const accepted = resolveDocSuggestions(edited, ['sg-1'], 'accept')
  expect(accepted.applied).toEqual(['sg-1'])
  expect(ids(accepted.body)[1]).toBe(target)
  expect(splitDocSuggestions(accepted.body).content).toBe('Intro\n\nTarget paragraph, reworded\n\nThe end\n')
})

test('the merge matches blocks by id: deleting one of two identical paragraphs is not mistaken for the other', () => {
  const base = 'Same\n\nSame\n'
  // Theirs deletes the FIRST copy; by text alone that looks like deleting the second.
  const theirs = edit(base, { index: 0, after: '' })
  expect(splitDocSuggestions(theirs).content).toBe('Same\n')
  expect(ids(theirs)).toEqual([ids(base)[1]])
  // Mine edits the first copy: the one theirs deleted. That is a conflict, not a silent loss.
  const mine = edit(base, { index: 0, after: 'Same, edited' })
  const merged = mergeArtifactBodies('doc', base, mine, theirs)
  expect(merged.ok).toBe(false)
  const kept = mergeArtifactBodies('doc', base, mine, theirs, { resolve: 'mine' })
  if (!kept.ok) throw new Error('expected a merge')
  expect(splitDocSuggestions(kept.body).content).toBe('Same, edited\n\nSame\n')
  expect(ids(kept.body)).toEqual(ids(base))
  // Mine edits the second copy instead: apart from theirs' deletion, so it merges.
  const second = edit(base, { index: 1, after: 'Same, edited' })
  const clean = mergeArtifactBodies('doc', base, second, theirs)
  if (!clean.ok) throw new Error(clean.conflicts.join(', '))
  expect(splitDocSuggestions(clean.body).content).toBe('Same, edited\n')
  expect(ids(clean.body)).toEqual([ids(base)[1]])
})

test('both sides rewriting one paragraph is one block conflict, and its id follows the text kept', () => {
  const base = 'Intro\n\nTarget\n\nEnd\n'
  const target = ids(base)[1]
  const mine = edit(base, { index: 1, after: 'Target, mine' })
  const theirs = edit(edit(base, { index: 1, after: 'Target, theirs' }), { index: 2, after: 'The end' })
  const result = mergeArtifactBodies('doc', base, mine, theirs)
  expect(result.ok).toBe(false)
  if (result.ok) return
  // Only the paragraph: never a "suggestion" unit for its id record.
  expect(result.units.map((u) => u.key)).toEqual(['blocks/1-2'])
  for (const side of ['mine', 'theirs'] as const) {
    const settled = mergeArtifactBodies('doc', base, mine, theirs, { resolve: side })
    if (!settled.ok) throw new Error(settled.conflicts.join(', '))
    expect(splitDocSuggestions(settled.body).content).toBe(`Intro\n\nTarget, ${side}\n\nThe end\n`)
    expect(ids(settled.body)[1]).toBe(target)
  }
})

test('a body without ids merges exactly as before; a body with ids merges with one without', () => {
  const base = 'One\n\nTwo\n\nThree\n'
  const plain = mergeArtifactBodies('doc', base, 'One\n\nTwo!\n\nThree\n', 'One\n\nTwo\n\nThree!\n')
  expect(plain).toEqual({ ok: true, body: 'One\n\nTwo!\n\nThree!\n' })
  // An old client (no sidecar) edits Three; this one edits Two and records its id.
  const mine = edit(base, { index: 1, after: 'Two!' })
  const merged = mergeArtifactBodies('doc', base, mine, 'One\n\nTwo\n\nThree!\n')
  if (!merged.ok) throw new Error(merged.conflicts.join(', '))
  expect(splitDocSuggestions(merged.body).content).toBe('One\n\nTwo!\n\nThree!\n')
  expect(ids(merged.body)[1]).toBe(ids(base)[1])
})
