import { z } from 'zod/v4'

const frame = z.number().int().nonnegative()
const id = z.string().min(1).max(200)
export const VIDEO_SELECTION_INTENT = 'edit-selected-video-target'

/** Zero-based timeline coordinates. The last selected frame precedes endFrame. */
export const videoTimelineRangeSchema = z.strictObject({ startFrame: frame, endFrame: frame })
  .refine(({ startFrame, endFrame }) => startFrame < endFrame, 'Choose a range of at least one frame')
export type VideoTimelineRange = z.infer<typeof videoTimelineRangeSchema>

export const videoArtifactSelectionSchema = z.strictObject({
  kind: z.literal('video'),
  playheadFrame: frame.optional(),
  clipId: id.optional(),
  titleId: id.optional(),
  captionId: id.optional(),
  captionClipId: id.optional(),
  audioId: id.optional(),
  range: videoTimelineRangeSchema.optional(),
}).refine(({ captionId, captionClipId }) => !captionClipId || Boolean(captionId), 'Choose the caption for this clip')
export type VideoArtifactSelection = z.infer<typeof videoArtifactSelectionSchema>

export const videoCommentAnchorSchema = z.strictObject({
  kind: z.literal('video'),
  /** Absolute position when attached to the timeline, or the original position of a clip anchor. */
  frame: frame.optional(),
  clipId: id.optional(),
  titleId: id.optional(),
  captionId: id.optional(),
  captionClipId: id.optional(),
  captionSourceClipId: id.optional(),
  captionSourceFrame: frame.optional(),
  audioId: id.optional(),
  audioSourceFrame: frame.optional(),
  range: videoTimelineRangeSchema.optional(),
  /** Position measured from the start of the selected clip. Absent on older anchors. */
  clipOffsetFrame: frame.optional(),
  /** Frame within the source media, stable across trims and moves of the clip. */
  clipSourceFrame: frame.optional(),
}).superRefine(({ frame, clipId, titleId, captionId, captionClipId, captionSourceClipId, captionSourceFrame,
  audioId, audioSourceFrame, range, clipOffsetFrame, clipSourceFrame }, ctx) => {
  const targets = [clipId, titleId, captionId, audioId, range].filter((target) => target !== undefined).length
  if (targets > 1 || (targets === 0 && frame === undefined) || (frame !== undefined && targets > 0 && !clipId))
    ctx.addIssue({ code: 'custom', message: 'Choose one frame, range, clip, title, caption or audio target' })
  if (clipOffsetFrame !== undefined && clipId === undefined)
    ctx.addIssue({ code: 'custom', path: ['clipOffsetFrame'], message: 'Choose a clip for this offset' })
  if (clipSourceFrame !== undefined && clipId === undefined)
    ctx.addIssue({ code: 'custom', path: ['clipSourceFrame'], message: 'Choose a clip for this source frame' })
  if (!captionId && (captionClipId !== undefined || captionSourceClipId !== undefined || captionSourceFrame !== undefined))
    ctx.addIssue({ code: 'custom', path: ['captionId'], message: 'Choose a caption for this source position' })
  if (!audioId && audioSourceFrame !== undefined)
    ctx.addIssue({ code: 'custom', path: ['audioId'], message: 'Choose an audio track for this source frame' })
})
export type VideoCommentAnchor = z.infer<typeof videoCommentAnchorSchema>
