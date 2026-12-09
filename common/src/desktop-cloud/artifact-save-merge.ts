import { z } from 'zod/v4'

import type { ArtifactMergeConflictClass, ArtifactMergeSide } from './artifact-merge'
import type { ArtifactActiveUnit } from './artifact-merge-units'

/**
 * The server merge of a stale artifact save (COD-2078): the wire contract between `PUT
 * artifacts/:id` and the editors (web, Desktop, iOS, Android).
 *
 * A save that opts in (`merge` on the request) and whose `expectedRevision` is no longer head is
 * merged by the server into the head (artifact-merge.ts, settled by the server's conflict rule)
 * instead of refused. Without `merge` a save behaves exactly as before: a stale one is a 409.
 *
 * Rollback: the server says it merges by putting `saveMerge: ARTIFACT_SAVE_MERGE_VERSION` on the
 * artifact read (`GET artifacts/:id`) and on the save's answer (200 and 409). A client sends
 * `merge` only while the last answer it got carried that (`artifactSaveRequest`). The request
 * schema is strict, so a reverted server would refuse `merge` with a 400: a client that never
 * saw the advertisement sends the old shape and keeps its 409 path.
 */

/** The response field that advertises the server merge, and its version. */
export const ARTIFACT_SAVE_MERGE_ADVERT = 'saveMerge'
export const ARTIFACT_SAVE_MERGE_VERSION = 1

const id = z.string().min(1).max(200)
const ids = z.array(id).min(1).max(50)

/** One unit the saver is in (artifact-merge-units.ts `ArtifactActiveUnit`), bounded. */
export const artifactActiveUnitSchema = z.discriminatedUnion('kind', [
  z.object({ kind: z.literal('doc'), blockId: id }).strict(),
  z.object({ kind: z.literal('sheet'), tabId: id, range: z.string().min(1).max(40).optional() }).strict(),
  z.object({ kind: z.literal('slides'), slideId: id, elementIds: ids.optional() }).strict(),
  z.object({ kind: z.literal('whiteboard'), elementIds: ids }).strict(),
  z.object({ kind: z.literal('data'), blockId: id }).strict(),
  z.object({ kind: z.literal('design'), boardId: id.optional(), nodeId: id.optional() }).strict(),
  z.object({ kind: z.literal('pdf'), pageId: id.optional(), markId: id.optional(), fieldName: id.optional() }).strict(),
  z.object({ kind: z.literal('video'), clipId: id.optional(), titleId: id.optional(), captionId: id.optional() }).strict(),
])

/**
 * The save's opt-in to the server merge. Its logical save id is the `x-freebuff-artifact-save`
 * header's (never a second key): with it, a retry of a save that already committed is answered
 * with that save's result and writes nothing.
 */
export const artifactSaveMergeRequestSchema = z
  .object({
    /** The units the saver is in (cursor, selection, an open cell editor): the answer flags conflicts inside them. */
    activeUnits: z.array(artifactActiveUnitSchema).max(8).optional(),
  })
  .strict()
export type ArtifactSaveMergeRequest = z.infer<typeof artifactSaveMergeRequestSchema>

/**
 * Why a conflicted unit went the way it did (the server's rule, freebuff-artifacts/merge-rule.ts):
 * `person_over_buffy` (a person and Buffy changed it; the person's change stands), `edit_kept`
 * (one side deleted it, the other edited it; the edit stands), `later_save` (both replaced it; the
 * save arriving now wins, and the version it replaced stays in History).
 */
export type ArtifactSaveMergeReason = 'person_over_buffy' | 'edit_kept' | 'later_save'

/** A unit both sides changed that the server settled. `side` names the version that stands. */
export type ArtifactSaveMergeUnit = {
  key: string
  label: string
  class: Exclude<ArtifactMergeConflictClass, 'disjoint' | 'whole_body'>
  side: ArtifactMergeSide
  reason: ArtifactSaveMergeReason
  /** Set when the unit is one of the request's `activeUnits`. */
  inActiveUnit?: true
}

/** On an opted-in save's 200, beside `artifact`, `body` and `role`. */
export type ArtifactSaveMergeResult = {
  /** The save's base was stale and the server merged it into the head. */
  merged: boolean
  /** How the server judged the base: `current` (it was head), `live` or `stale` (see `ARTIFACT_MERGE_LIVE_BASE_MS`). */
  base: 'current' | 'live' | 'stale'
  /** This logical save had already committed (a retry): nothing was written now; `body` is the head. */
  replayed?: true
  /** The revision this logical save committed as (on a replay, earlier than the head). */
  savedRevision: number
  /** Units both sides changed and the server settled; empty when the merge was clean. */
  units: ArtifactSaveMergeUnit[]
  /** Units both sides changed inside the same text that kept both changes (`disjoint`). */
  kept: Array<{ key: string; label: string; inActiveUnit?: true }>
  /**
   * The head revision this save replaced a unit of: that exact version stays openable in History.
   * Absent when no committed change lost.
   */
  overwritten?: { revision: number }
}

/** A conflicted unit on an opted-in save's 409, its values as the saver's role may see them. */
export type ArtifactSaveConflict = {
  key: string
  label: string
  class: Exclude<ArtifactMergeConflictClass, 'disjoint'>
  scope: 'unit' | 'whole_body'
  /** Whole-body: why the merge could not be cut into units. */
  reason?: string
  /** The unit on each side (left out when that side lacks it, and always on a whole-body conflict). */
  base?: unknown
  mine?: unknown
  theirs?: unknown
  blockIds?: string[]
  inActiveUnit?: true
}

/**
 * The 409 `code` an opted-in save may get, beside the old `currentRevision`:
 * `merge_conflict` (units the rule does not settle: a stale base, a whole-body or invalid merge;
 * `conflicts` lists them), `merge_base_unavailable` (the server no longer holds the save's base).
 */
export const ARTIFACT_SAVE_MERGE_REFUSALS = ['merge_conflict', 'merge_base_unavailable'] as const
export type ArtifactSaveMergeRefusal = (typeof ARTIFACT_SAVE_MERGE_REFUSALS)[number]

/** Whether a server answer (artifact read, save 200 or 409 body) advertised the server merge. */
export function artifactServerMerges(answer: unknown): boolean {
  return (
    typeof answer === 'object' &&
    answer !== null &&
    (answer as Record<string, unknown>)[ARTIFACT_SAVE_MERGE_ADVERT] === ARTIFACT_SAVE_MERGE_VERSION
  )
}

/**
 * The body of `PUT artifacts/:id` as a client sends it: `merge` only when the server's last
 * answer advertised it (`artifactServerMerges`), so a reverted server gets the old shape.
 */
export function artifactSaveRequest<B>(input: {
  expectedRevision: number
  body: B
  linkToken?: string
  serverMerges: boolean
  merge?: ArtifactSaveMergeRequest
}): { expectedRevision: number; body: B; linkToken?: string; merge?: ArtifactSaveMergeRequest } {
  return {
    expectedRevision: input.expectedRevision,
    body: input.body,
    ...(input.linkToken !== undefined ? { linkToken: input.linkToken } : {}),
    ...(input.serverMerges ? { merge: input.merge ?? {} } : {}),
  }
}
