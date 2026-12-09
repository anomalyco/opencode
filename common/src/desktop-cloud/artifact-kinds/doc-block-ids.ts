/**
 * Stable ids for doc blocks: "this paragraph", through edits of its text, moves and edits around
 * it, for comment anchors, Buffy's ops by id, the three-way merge (artifact-merge.ts) and presence.
 *
 * A block's id is derived from its text (`b-<hash>`, repeats numbered `.1`, `.2`…) unless the
 * sidecar (doc-suggestions.ts) holds an `id` record for it. Every edit made through
 * `carryDocBlockIds` (the editor, Buffy's doc ops, accepting a suggestion, restoring a version)
 * writes a record for each block whose id its new text would no longer derive, and drops the
 * ones it no longer needs. So an existing doc gets its ids on first read without any rewrite,
 * and its sidecar grows only by the blocks someone edited. A reader that ignores the sidecar
 * (an old app, a plain Markdown viewer) still reads the doc, and falls back to content.
 */

import { docBlockHash, docBodyLayout, type DocBlockRange } from './doc-blocks'
import type { DocBlockEdit } from './doc-tabs'
import { joinDocSuggestions, splitDocSuggestions, type DocBlockIdRecord, type DocSuggestionRecord } from './doc-suggestions'

/** Which blocks the kept records actually claim, without assigning new derived ids. */
function keptIds(hashes: string[], records: readonly DocSuggestionRecord[]): Map<number, string> {
  const kept = records.filter((record): record is DocBlockIdRecord => record.kind === 'id')
  const assigned = new Map<number, string>()
  const used = new Set<string>()
  const positions = new Map<string, number[]>()
  hashes.forEach((hash, index) => {
    const matches = positions.get(hash) ?? []
    matches.push(index)
    positions.set(hash, matches)
  })
  // Explicit occurrences claim their slot before legacy records or derived ids do.
  for (const record of kept) {
    if (record.occurrence === undefined) continue
    const index = positions.get(record.hash)?.[record.occurrence]
    if (index === undefined || assigned.has(index) || used.has(record.id)) continue
    assigned.set(index, record.id)
    used.add(record.id)
  }
  for (const record of kept) {
    if (record.occurrence !== undefined || used.has(record.id)) continue
    const index = positions.get(record.hash)?.find((candidate) => !assigned.has(candidate))
    if (index === undefined) continue
    assigned.set(index, record.id)
    used.add(record.id)
  }
  return assigned
}

/** The id of each block of `content`, in order. Legacy hash-only records claim matches in order. */
export function docBlockIds(
  content: string,
  records: readonly DocSuggestionRecord[],
  layout: readonly DocBlockRange[] = docBodyLayout(content),
): string[] {
  return blockIdsForHashes(layout.map((block) => docBlockHash(block.source)), records)
}

function blockIdsForHashes(hashes: string[], records: readonly DocSuggestionRecord[]): string[] {
  const assigned = keptIds(hashes, records)
  // Reserve even an invalid claim, so its id cannot silently become a derived id elsewhere.
  const used = new Set(records.filter((record) => record.kind === 'id').map((record) => record.id))
  const counts = new Map<string, number>()
  return hashes.map((hash, index) => {
    const keptId = assigned.get(index)
    if (keptId) return keptId
    for (let n = counts.get(hash) ?? 0; ; n++) {
      const id = n === 0 ? `b-${hash}` : `b-${hash}.${n}`
      if (used.has(id)) continue
      counts.set(hash, n + 1)
      used.add(id)
      return id
    }
  })
}

export function docBlockIndexOfId(content: string, records: readonly DocSuggestionRecord[], id: string): number {
  return docBlockIds(content, records).indexOf(id)
}

/**
 * Carry identities through a known edit, or refuse when it unexpectedly reparses other blocks.
 * Every block keeps its id through the edit: a rewritten block (typed into, a split's first part,
 * a merge's first block, `pairDocBlocks`) and a moved one; new blocks are minted from their text.
 * The records returned hold only the ids a plain read would not derive (`b-<hash>`), so a doc
 * nobody edited never gains a sidecar and an old body round-trips byte for byte.
 */
export function carryDocBlockIds(
  content: string,
  records: readonly DocSuggestionRecord[],
  edit: DocBlockEdit,
  next: string,
  keepId?: string,
): DocSuggestionRecord[] | null {
  const layout = docBodyLayout(content)
  const before = docBlockIds(content, records, layout)
  const span = edit.span ?? 1
  const desired: Array<string | undefined> = [...before]
  const expectedSources = layout.map((block) => block.source)
  if (edit.moveTo !== undefined) {
    const moving = desired.splice(edit.index, span)
    const movingSources = expectedSources.splice(edit.index, span)
    const destination = Math.max(0, Math.min(desired.length, edit.moveTo))
    desired.splice(destination, 0, ...moving)
    expectedSources.splice(destination, 0, ...movingSources)
  } else {
    const replacementSources = docBodyLayout(edit.after).map((block) => block.source)
    const count = replacementSources.length
    // Every replaced block's id follows its text (an edit, a split's first part, a merge's first
    // block): the same text first, then by position (`pairDocBlocks`). The rest are minted.
    const replaced = before.slice(edit.index, edit.index + span)
    let replacements: Array<string | undefined> = pairDocBlocks(expectedSources.slice(edit.index, edit.index + span), replacementSources)
      .map((from) => (from === undefined ? undefined : replaced[from]))
    if (keepId && count > 0 && span > 0) {
      replacements = replacements.map((id) => (id === keepId ? undefined : id))
      replacements[0] = keepId
    }
    desired.splice(edit.index, span, ...replacements)
    expectedSources.splice(edit.index, span, ...replacementSources)
  }
  const blocks = docBodyLayout(next)
  if (blocks.length !== desired.length || blocks.some((block, index) => block.source !== expectedSources[index])) return null
  const reserved = new Set(desired.filter((id): id is string => id !== undefined))
  const hashes = blocks.map((block) => docBlockHash(block.source))
  const natural = blockIdsForHashes(hashes, [])
  const totals = new Map<string, number>()
  for (const hash of hashes) {
    totals.set(hash, (totals.get(hash) ?? 0) + 1)
  }
  const occurrences = new Map<string, number>()
  const others: DocSuggestionRecord[] = records.filter((record) => record.kind !== 'id')
  const all: DocBlockIdRecord[] = []
  const needed: boolean[] = []
  const final: string[] = []
  hashes.forEach((hash, index) => {
    const occurrence = occurrences.get(hash) ?? 0
    occurrences.set(hash, occurrence + 1)
    let id = desired[index]
    if (!id) {
      // Minted from the new text, as a body read without records derives it: deterministic.
      for (let suffix = 0; ; suffix++) {
        const candidate = suffix === 0 ? `b-${hash}` : `b-${hash}.${suffix}`
        if (reserved.has(candidate)) continue
        id = candidate
        reserved.add(id)
        break
      }
    }
    final.push(id)
    all.push({ id, kind: 'id', hash, ...(totals.get(hash)! > 1 ? { occurrence } : {}) })
    needed.push(id !== natural[index])
  })
  // Only ids a plain read would not derive are written: a doc nobody edited keeps no sidecar, and
  // an edit undone drops its record again. When the reduced sidecar would read back differently,
  // every block's id is written instead.
  const reduced = [...others, ...all.filter((_, index) => needed[index])]
  if (arraysEqual(docBlockIds(next, reduced, blocks), final)) return reduced
  return [...others, ...all]
}

const arraysEqual = (a: readonly string[], b: readonly string[]) => a.length === b.length && a.every((item, index) => item === b[index])

/** Above this many cells, blocks are paired by position only. */
const MAX_PAIR_CELLS = 1_000_000

/**
 * Which of `before`'s blocks each of `after`'s blocks continues: the same text first (a longest
 * common subsequence), then, between those, by position (an edited block, a split's first part,
 * a merge's first block). Undefined: a new block.
 */
export function pairDocBlocks(before: readonly string[], after: readonly string[]): Array<number | undefined> {
  const pairs: Array<[number, number]> = []
  if (before.length * after.length <= MAX_PAIR_CELLS) {
    const width = after.length + 1
    const lcs = new Uint32Array((before.length + 1) * width)
    for (let i = before.length - 1; i >= 0; i--)
      for (let j = after.length - 1; j >= 0; j--)
        lcs[i * width + j] = before[i] === after[j] ? lcs[(i + 1) * width + j + 1] + 1 : Math.max(lcs[(i + 1) * width + j], lcs[i * width + j + 1])
    let i = 0
    let j = 0
    while (i < before.length && j < after.length) {
      if (before[i] === after[j]) {
        pairs.push([i, j])
        i++
        j++
      } else if (lcs[(i + 1) * width + j] >= lcs[i * width + j + 1]) i++
      else j++
    }
  }
  pairs.push([before.length, after.length])
  const out: Array<number | undefined> = Array(after.length).fill(undefined)
  let pi = 0
  let pj = 0
  for (const [bi, aj] of pairs) {
    for (let k = 0; k < Math.min(bi - pi, aj - pj); k++) out[pj + k] = pi + k
    if (aj < after.length) out[aj] = bi
    pi = bi + 1
    pj = aj + 1
  }
  return out
}

/** Bind a known block to an id. Callers applying edits should use carryDocBlockIds. */
export function keepBlockId(
  records: readonly DocSuggestionRecord[],
  id: string,
  source: string,
  content: string,
  blockIndex?: number,
): DocSuggestionRecord[] {
  const hash = docBlockHash(source.replace(/\r\n?/g, '\n'))
  const blocks = docBodyLayout(content)
  const matching = blocks.flatMap((block, index) => docBlockHash(block.source) === hash ? [index] : [])
  const existing = docBlockIndexOfId(content, records, id)
  const index = blockIndex ?? (matching.includes(existing) ? existing : matching.length === 1 ? matching[0] : -1)
  if (index < 0 || docBlockHash(blocks[index]?.source ?? '') !== hash) return pruneBlockIds(content, records)
  const occurrence = blocks.slice(0, index).filter((block) => docBlockHash(block.source) === hash).length
  const record: DocBlockIdRecord = { id, kind: 'id', hash, ...(matching.length > 1 ? { occurrence } : {}) }
  return pruneBlockIds(content, [...records.filter((item) => item.id !== id), record])
}

/** Remove missing or duplicate claims. An explicit occurrence never falls back to another match. */
export function pruneBlockIds(content: string, records: readonly DocSuggestionRecord[]): DocSuggestionRecord[] {
  const hashes = docBodyLayout(content).map((block) => docBlockHash(block.source))
  const ids = new Set(keptIds(hashes, records).values())
  const seen = new Set<string>()
  return records.filter((record) => {
    if (record.kind !== 'id') return true
    if (!ids.has(record.id) || seen.has(record.id)) return false
    seen.add(record.id)
    return true
  })
}

export const hasKeptBlockId = (records: readonly DocSuggestionRecord[], id: string) =>
  records.some((record) => record.kind === 'id' && record.id === id)

/**
 * Raw replacements cannot prove which identical paragraph a copied sidecar meant. Require a
 * guarded block edit when a retained identity's duplicate group changed around it.
 */
export function docBlockIdWriteRefusal(stored: string, next: string): string | null {
  const before = splitDocSuggestions(stored)
  const after = splitDocSuggestions(next)
  const beforeBlocks = docBodyLayout(before.content)
  const afterBlocks = docBodyLayout(after.content)
  const beforeIds = docBlockIds(before.content, before.suggestions)
  const afterIds = docBlockIds(after.content, after.suggestions)
  const retained = new Map(after.suggestions.filter((record) => record.kind === 'id').map((record) => [record.id, record]))
  for (const record of before.suggestions) {
    if (record.kind !== 'id') continue
    const previous = beforeIds.indexOf(record.id)
    if (!retained.has(record.id)) {
      if (afterIds.includes(record.id)) return 'This replacement would reuse a paragraph identity. Keep its block records or use guarded block patch operations.'
      continue
    }
    const current = afterIds.indexOf(record.id)
    if (previous < 0 || current < 0) return 'Block identities no longer match. Read the artifact again and use guarded block patch operations.'
    const hash = docBlockHash(afterBlocks[current].source)
    const beforeCount = beforeBlocks.filter((block) => docBlockHash(block.source) === hash).length
    const afterCount = afterBlocks.filter((block) => docBlockHash(block.source) === hash).length
    if (Math.max(beforeCount, afterCount) > 1 &&
      (beforeCount !== afterCount || previous !== current || beforeBlocks[previous].source !== afterBlocks[current].source)) {
      const shown = afterBlocks[current].source.replace(/\s+/g, ' ').trim().slice(0, 80)
      return `A full replacement cannot identify duplicate paragraphs safely ("${shown}"). Use guarded block patch operations for this change.`
    }
  }
  return null
}

const PATCH_INSTEAD =
  'Use field patch, not body or json. One block: {"op":"replaceBlock","block":0,"hash":"<hash from the outline>","markdown":"…"}. One tab: {"op":"setTab","tab":"tab-1","markdown":"…"}. Do not send the full body or this same replacement again.'

/**
 * Put a kept id back on a paragraph whose text is still unique, when a full
 * rewrite dropped the sidecar. Duplicate paragraphs are left alone: a raw
 * rewrite cannot say which copy an id belonged to.
 */
function reattachUniqueDocBlockIds(stored: string, next: string): string | null {
  const before = splitDocSuggestions(stored)
  const after = splitDocSuggestions(next)
  const kept = before.suggestions.filter((record): record is DocBlockIdRecord => record.kind === 'id')
  if (kept.length === 0) return null
  const counts = (blocks: { source: string }[]) => {
    const map = new Map<string, number>()
    for (const block of blocks) {
      const hash = docBlockHash(block.source)
      map.set(hash, (map.get(hash) ?? 0) + 1)
    }
    return map
  }
  const beforeCounts = counts(docBodyLayout(before.content))
  const afterCounts = counts(docBodyLayout(after.content))
  const already = new Set(after.suggestions.filter((record) => record.kind === 'id').map((record) => record.id))
  const added: DocBlockIdRecord[] = []
  for (const record of kept) {
    if (already.has(record.id)) continue
    const beforeCount = beforeCounts.get(record.hash) ?? 0
    const afterCount = afterCounts.get(record.hash) ?? 0
    if (beforeCount !== 1 || afterCount !== 1) continue
    added.push(record)
    already.add(record.id)
  }
  if (added.length === 0) return null
  return joinDocSuggestions(after.content, [...after.suggestions, ...added])
}

/**
 * A doc body or find/replace the agent sent. Unchanged when the write is already
 * safe. A rewrite that only dropped sidecar ids for paragraphs that are still
 * unique gets those ids back. Anything else is refused, naming the patch to send.
 */
export function settleDocAgentWrite(
  stored: string,
  next: string,
): { ok: true; body: string } | { ok: false; error: string } {
  if (!docBlockIdWriteRefusal(stored, next)) return { ok: true, body: next }
  const repaired = reattachUniqueDocBlockIds(stored, next)
  if (repaired && !docBlockIdWriteRefusal(stored, repaired)) return { ok: true, body: repaired }
  const reason = docBlockIdWriteRefusal(stored, next)!
  return { ok: false, error: `block_id_refusal: ${reason} ${PATCH_INSTEAD}` }
}
