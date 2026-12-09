import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

import { describe, expect, test } from 'bun:test'

import { ARTIFACT_MERGE_CONFLICT_CLASSES, mergeArtifact, mergeArtifactBodies, type ArtifactMergeReportOptions } from './artifact-merge'
import { artifactConflictInUnit, remapSheetAnchor, type ArtifactActiveUnit } from './artifact-merge-units'

import type { ArtifactKind } from './artifacts'

/**
 * The shared merge vectors (fixtures/artifact-merge-vectors/<kind>.json): the contract for the
 * server merge (MP 09) and client sync (MP 11), in plain JSON so the iOS and Android ports run
 * the same files. Format `artifact-merge-vectors/1`, one file per kind:
 *
 * - `base`, `mine`, `theirs`: a doc's Markdown as a string; any other kind's body as a JSON value
 *   (a port stringifies it), or `{ "$raw": "…" }` for a body sent as that exact text.
 * - `options`: `resolve` (a side, or `{ key: side }`), `authors` (`{ mine?, theirs? }`, each
 *   `person` or `buffy`), `mineIsOwner`, and `active` (the unit the user is in,
 *   artifact-merge-units.ts).
 * - `expect`: `{ ok: true, body, merged?, resolved?, anchors? }`, where `body` compares as JSON
 *   (exact text for a doc), `merged` lists the keys of units both sides changed and both kept
 *   (class `disjoint`); or `{ ok: false, whole, conflicts }`, each conflict with `key`, `class`,
 *   `scope`, `settleable`, `reason` (whole-body), `blockIds` (doc), each side's value when it holds the unit (left out on a whole-body
 *   conflict), and `inActiveUnit` when `options.active` is set.
 * - `anchorChecks` (sheet): a comment anchor written against a side and where it lands.
 * - `rule`: the server rule's outcome with a live and with a stale base: `merged`, `reject` (409),
 *   a side, or a map of key to side; `liveBody` is the body the live outcome commits. The rule is
 *   the server's (packages/internal/src/freebuff-artifacts/merge-rule.ts), and its test
 *   (`__tests__/merge-rule.test.ts` there) checks these fields against it.
 */

type Body = unknown
type ConflictExpect = {
  key: string
  class: string
  scope: string
  settleable: boolean
  reason?: string
  blockIds?: string[]
  base?: unknown
  mine?: unknown
  theirs?: unknown
  inActiveUnit?: boolean
}
type Vector = {
  name: string
  class: string
  base: Body
  mine: Body
  theirs: Body
  options?: { resolve?: ArtifactMergeReportOptions['resolve']; authors?: ArtifactMergeReportOptions['authors']; mineIsOwner?: boolean; active?: ArtifactActiveUnit }
  expect:
    | { ok: true; body: Body; merged?: string[]; resolved?: Array<{ key: string; class: string; side: string }>; anchors?: unknown }
    | { ok: false; whole: boolean; conflicts: ConflictExpect[] }
  anchorChecks?: Array<{ side: 'base' | 'mine' | 'theirs'; anchor: { tabId: string; range: string }; expect: { tabId: string; range: string } | null }>
  rule: { live: unknown; stale: unknown; liveBody?: Body }
}
type VectorFile = { format: string; kind: ArtifactKind; vectors: Vector[] }

const DIR = join(import.meta.dir, 'fixtures', 'artifact-merge-vectors')
const files = readdirSync(DIR).filter((name) => name.endsWith('.json')).sort()

const text = (kind: ArtifactKind, body: Body): string => {
  if (kind === 'doc') return body as string
  if (body !== null && typeof body === 'object' && '$raw' in body) return (body as { $raw: string }).$raw
  return JSON.stringify(body)
}
const value = (kind: ArtifactKind, body: string): unknown => (kind === 'doc' ? body : JSON.parse(body))

/** The scenario classes every kind's file must cover (Buffy versus a person is its own scenario). */
const SCENARIOS = ['disjoint', 'competing_replacement', 'delete_vs_edit', 'reorder_vs_edit', 'buffy_vs_person']

test('a vector file per kind', () => {
  expect(files.map((name) => name.replace(/\.json$/, ''))).toEqual(['data', 'design', 'doc', 'pdf', 'sheet', 'slides', 'video', 'whiteboard'])
})

for (const file of files) {
  const set = JSON.parse(readFileSync(join(DIR, file), 'utf8')) as VectorFile
  const kind = set.kind
  describe(`merge vectors: ${kind}`, () => {
    test('format, and every conflict class has a scenario', () => {
      expect(set.format).toBe('artifact-merge-vectors/1')
      const covered = new Set(set.vectors.map((v) => v.class))
      for (const scenario of SCENARIOS) expect(covered.has(scenario), `${kind} covers ${scenario}`).toBe(true)
    })
    for (const vector of set.vectors) {
      test(vector.name, () => {
        const [b, m, t] = [vector.base, vector.mine, vector.theirs].map((body) => text(kind, body)) as [string, string, string]
        const options = vector.options ?? {}
        const report = mergeArtifact(kind, b, m, t, {
          ...(options.resolve ? { resolve: options.resolve } : {}),
          ...(options.authors ? { authors: options.authors } : {}),
          ...(options.mineIsOwner ? { mineIsOwner: true } : {}),
          budgetMs: 60_000,
        })
        expect(report.ok).toBe(vector.expect.ok)
        if (report.ok && vector.expect.ok) {
          if (kind === 'doc') expect(report.body).toBe(vector.expect.body as string)
          else expect(value(kind, report.body)).toEqual(vector.expect.body)
          if (vector.expect.merged) expect(report.merged.map((u) => u.key)).toEqual(vector.expect.merged)
          if (vector.expect.resolved) expect(report.resolved.map((u) => ({ key: u.key, class: u.class, side: u.side }))).toEqual(vector.expect.resolved)
          if (vector.expect.anchors) expect(report.anchors).toEqual(vector.expect.anchors as never)
          for (const check of vector.anchorChecks ?? []) {
            const steps = report.anchors?.[check.side] ?? []
            expect(remapSheetAnchor(check.anchor, steps)).toEqual(check.expect)
          }
          // The plain API agrees with the detailed one.
          expect(mergeArtifactBodies(kind, b, m, t, options.resolve && typeof options.resolve !== 'function' ? { resolve: options.resolve } : {})).toMatchObject({ ok: true, body: report.body })
        } else if (!report.ok && !vector.expect.ok) {
          expect(report.whole).toBe(vector.expect.whole)
          expect(report.conflicts.length).toBe(vector.expect.conflicts.length)
          report.conflicts.forEach((conflict, i) => {
            const want = vector.expect.ok ? undefined : vector.expect.conflicts[i]!
            expect(ARTIFACT_MERGE_CONFLICT_CLASSES).toContain(conflict.class)
            expect({ key: conflict.key, class: conflict.class, scope: conflict.scope, settleable: conflict.settleable }).toEqual({
              key: want!.key,
              class: want!.class as never,
              scope: want!.scope as never,
              settleable: want!.settleable,
            })
            expect(conflict.reason).toBe(want!.reason as never)
            expect(conflict.blockIds).toEqual(want!.blockIds)
            if (conflict.scope === 'unit') for (const side of ['base', 'mine', 'theirs'] as const) expect(conflict[side]).toEqual(want![side])
            if (options.active) expect(artifactConflictInUnit(conflict, options.active)).toBe(want!.inActiveUnit!)
          })
        }
      })
    }
  })
}
