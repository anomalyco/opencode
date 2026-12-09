import { parseAddress, parseRange } from './artifact-kinds/sheet-address'
import { deleteRemap, insertRemap, remapLocalRange } from './artifact-kinds/sheet-structure'

import type { ArtifactMergeConflict, ArtifactSheetLineStep } from './artifact-merge'
import type { ArtifactKind } from './artifacts'

/**
 * "The unit the user is in" (their selection or cursor) per kind, and which merge keys
 * (artifact-merge.ts) fall inside it: the one mapping the server (MP 09, a saver's active units)
 * and every client use, so a conflict "where you are editing" means the same thing everywhere.
 *
 * | kind       | active unit                         | merge keys inside it                                            |
 * |------------|-------------------------------------|-----------------------------------------------------------------|
 * | doc        | `blockId` (doc-block-ids.ts)        | any conflict whose `blockIds` holds it (keys are `blocks/<s>-<e>`, base positions) |
 * | sheet      | `tabId`, optional `range` (`A1:B2`) | `tabs/<tabId>`, `tabs/<tabId>:lines`, `tabs/<tabId>/cells`; `tabs/<tabId>/cells/<A1>` inside `range`; any other `tabs/<tabId>/…` when no `range` |
 * | slides     | `slideId`, optional `elementIds`    | `slides/<slideId>` and its fields; `slides/<slideId>/elements/<id>` for the elements (all, without `elementIds`) |
 * | whiteboard | `elementIds`                        | `elements/<id>`                                                 |
 * | data       | `blockId`                           | `blocks/<blockId>`                                              |
 * | design     | `nodeId` and/or `boardId`           | `nodes/<nodeId>` (and `:parent`, `:children`, `:cycle`); `boards/<boardId>` |
 * | pdf        | `pageId`, `markId`, `fieldName`     | `pages/<pageId>`, `marks/<markId>`, `fields/<fieldName>`         |
 * | video      | `clipId`, `titleId`, `captionId`    | `clips/<id>`, `titles/<id>`, `captions/<id>`                     |
 *
 * A key "under" a prefix is the prefix itself or the prefix followed by `/` or `:`. A whole-body
 * conflict is inside every unit.
 */
export type ArtifactActiveUnit =
  | { kind: 'doc'; blockId: string }
  | { kind: 'sheet'; tabId: string; range?: string }
  | { kind: 'slides'; slideId: string; elementIds?: string[] }
  | { kind: 'whiteboard'; elementIds: string[] }
  | { kind: 'data'; blockId: string }
  | { kind: 'design'; boardId?: string; nodeId?: string }
  | { kind: 'pdf'; pageId?: string; markId?: string; fieldName?: string }
  | { kind: 'video'; clipId?: string; titleId?: string; captionId?: string }

/** The merge-key prefixes an active unit covers (doc and sheet ranges need `artifactConflictInUnit`). */
export function artifactMergeKeysForUnit(unit: ArtifactActiveUnit): string[] {
  switch (unit.kind) {
    case 'doc':
      return []
    case 'sheet':
      return [`tabs/${unit.tabId}`]
    case 'slides':
      return unit.elementIds?.length
        ? unit.elementIds.map((id) => `slides/${unit.slideId}/elements/${id}`)
        : [`slides/${unit.slideId}`]
    case 'whiteboard':
      return unit.elementIds.map((id) => `elements/${id}`)
    case 'data':
      return [`blocks/${unit.blockId}`]
    case 'design':
      return [...(unit.nodeId ? [`nodes/${unit.nodeId}`] : []), ...(unit.boardId && !unit.nodeId ? [`boards/${unit.boardId}`] : [])]
    case 'pdf':
      return [
        ...(unit.pageId ? [`pages/${unit.pageId}`] : []),
        ...(unit.markId ? [`marks/${unit.markId}`] : []),
        ...(unit.fieldName ? [`fields/${unit.fieldName}`] : []),
      ]
    case 'video':
      return [
        ...(unit.clipId ? [`clips/${unit.clipId}`] : []),
        ...(unit.titleId ? [`titles/${unit.titleId}`] : []),
        ...(unit.captionId ? [`captions/${unit.captionId}`] : []),
      ]
  }
}

const under = (key: string, prefix: string) => key === prefix || key.startsWith(`${prefix}/`) || key.startsWith(`${prefix}:`)

/** Whether a conflict (or a `merged` unit) is inside the unit the user is in. */
export function artifactConflictInUnit(
  conflict: Pick<ArtifactMergeConflict, 'key' | 'blockIds'> & { scope?: ArtifactMergeConflict['scope'] },
  unit: ArtifactActiveUnit,
): boolean {
  if (conflict.scope === 'whole_body') return true
  if (unit.kind === 'doc') return conflict.blockIds?.includes(unit.blockId) ?? false
  if (unit.kind === 'slides' && unit.elementIds?.length) {
    // The slide's own fields (a conflict keyed by the slide itself) are where its elements are.
    if (conflict.key === `slides/${unit.slideId}` || conflict.key === `slides/${unit.slideId}:order`) return true
  }
  if (unit.kind === 'sheet' && unit.range) {
    const tab = `tabs/${unit.tabId}`
    if (conflict.key === tab || conflict.key === `${tab}:lines` || conflict.key === `${tab}/cells`) return true
    const cell = conflict.key.startsWith(`${tab}/cells/`) ? parseAddress(conflict.key.slice(`${tab}/cells/`.length)) : null
    const rect = parseRange(unit.range.toUpperCase())
    if (!cell || !rect) return false
    return cell.row >= rect.top && cell.row <= rect.bottom && cell.col >= rect.left && cell.col <= rect.right
  }
  return artifactMergeKeysForUnit(unit).some((prefix) => under(conflict.key, prefix))
}

/** The kinds the table above covers. */
export const ARTIFACT_ACTIVE_UNIT_KINDS: readonly ArtifactKind[] = ['doc', 'sheet', 'slides', 'whiteboard', 'data', 'design', 'pdf', 'video']

/**
 * A sheet anchor (`tabId` + `range`, as a comment or presence holds it) written against one side,
 * moved through that side's line steps (`ArtifactMergeReport.anchors[side]`) onto the merged
 * body: the same row/column remap the merge applied to cells. Null when every cell it named was
 * deleted.
 */
export function remapSheetAnchor<A extends { tabId: string; range: string }>(anchor: A, steps: readonly ArtifactSheetLineStep[]): A | null {
  let range: string | null = anchor.range
  for (const step of steps) {
    if (range === null) return null
    if (step.tabId !== anchor.tabId) continue
    // The axis length does not move an anchor; a huge one keeps every index in play.
    const length = 1 << 30
    const remap = step.op === 'insert' ? insertRemap(step.axis, step.at, step.count, length) : deleteRemap(step.axis, step.at, step.count, length)
    range = remapLocalRange(range.toUpperCase(), remap)
  }
  return range === null ? null : { ...anchor, range }
}
