import { z } from 'zod/v4'

import {
  getVideoTimeline,
  getVideoMedia,
  getVideoTitleStyle,
  VIDEO_MAX_CAPTIONS,
  videoAspectSchema,
  videoAssetRefSchema,
  videoAudioTrackSchema,
  videoAudioVolumeSchema,
  videoCaptionSchema,
  videoClipSchema,
  videoFrameSchema,
  videoIdSchema,
  videoMediaSchema,
  videoProjectSchema,
  videoSourceFrameSchema,
  videoTitleAnimationSchema,
  videoTitleSchema,
  videoTitleStyleSchema,
  videoTitleTextSchema,
  type VideoCaptionTiming,
  type VideoClip,
  type VideoProject,
  type VideoTitleStyle,
} from './video'

const clipId = { clipId: videoIdSchema }
const titleId = { titleId: videoIdSchema }
const captionId = { captionId: videoIdSchema }
const audioId = { audioId: videoIdSchema }

export const videoEditOpSchema = z.discriminatedUnion('op', [
  z.strictObject({ op: z.literal('addMedia'), media: videoMediaSchema }),
  z.strictObject({ op: z.literal('removeMedia'), assetRef: videoAssetRefSchema }),
  z.strictObject({ op: z.literal('addClip'), clip: videoClipSchema, beforeClipId: videoIdSchema.nullish() }),
  z.strictObject({ op: z.literal('trimClip'), ...clipId, sourceInFrame: videoSourceFrameSchema, sourceOutFrame: videoSourceFrameSchema }),
  z.strictObject({ op: z.literal('splitClip'), ...clipId, atFrame: videoFrameSchema, newClipId: videoIdSchema }),
  z.strictObject({ op: z.literal('mergeClips'), leftClipId: videoIdSchema, rightClipId: videoIdSchema }),
  z.strictObject({ op: z.literal('moveClip'), ...clipId, beforeClipId: videoIdSchema.nullable() }),
  z.strictObject({ op: z.literal('removeClip'), ...clipId }),
  z.strictObject({ op: z.literal('setClipMuted'), ...clipId, muted: z.boolean() }),
  z.strictObject({ op: z.literal('addCaption'), caption: videoCaptionSchema }),
  z.strictObject({ op: z.literal('addCaptions'), assetRef: videoAssetRefSchema, captions: z.array(videoCaptionSchema).min(1).max(VIDEO_MAX_CAPTIONS) }),
  z.strictObject({
    op: z.literal('updateCaption'), ...captionId,
    clipId: videoIdSchema.optional(),
    text: videoTitleTextSchema.optional(),
    sourceInFrame: videoSourceFrameSchema.optional(),
    sourceOutFrame: videoSourceFrameSchema.optional(),
  }),
  z.strictObject({ op: z.literal('removeCaption'), ...captionId }),
  z.strictObject({ op: z.literal('setAudioTrack'), track: videoAudioTrackSchema }),
  z.strictObject({
    op: z.literal('updateAudioTrack'), ...audioId,
    sourceInFrame: videoSourceFrameSchema.optional(),
    sourceOutFrame: videoSourceFrameSchema.optional(),
    startFrame: videoFrameSchema.optional(),
    volume: videoAudioVolumeSchema.optional(),
    fadeInFrames: videoFrameSchema.optional(),
    fadeOutFrames: videoFrameSchema.optional(),
  }),
  z.strictObject({ op: z.literal('removeAudioTrack'), ...audioId }),
  z.strictObject({ op: z.literal('addTitle'), title: videoTitleSchema }),
  z.strictObject({
    op: z.literal('updateTitle'),
    ...titleId,
    text: videoTitleTextSchema.optional(),
    startFrame: videoFrameSchema.optional(),
    endFrame: videoFrameSchema.optional(),
    animation: videoTitleAnimationSchema.nullable().optional(),
    style: videoTitleStyleSchema.nullable().optional(),
  }),
  z.strictObject({ op: z.literal('removeTitle'), ...titleId }),
  z.strictObject({ op: z.literal('setAspect'), aspect: videoAspectSchema }),
])

const videoEditOpsSchema = z.array(videoEditOpSchema).max(200)
export type VideoEditOp = z.infer<typeof videoEditOpSchema>
export type VideoEditResult = { ok: true; project: VideoProject } | { ok: false; error: string }

const done = (project: VideoProject): VideoEditResult => ({ ok: true, project })
const fail = (error: string): VideoEditResult => ({ ok: false, error })
const issueSummary = (issues: readonly z.core.$ZodIssue[]): string =>
  issues.slice(0, 3).map((issue) => `${issue.path.length ? `${issue.path.join('.')}: ` : ''}${issue.message}`).join('; ')

function insertClip(clips: readonly VideoClip[], clip: VideoClip, beforeClipId: string | null | undefined) {
  const index = beforeClipId == null ? clips.length : clips.findIndex(({ id }) => id === beforeClipId)
  if (index < 0) return null
  return [...clips.slice(0, index), clip, ...clips.slice(index)]
}

type SourceRange = Pick<VideoClip, 'sourceInFrame' | 'sourceOutFrame'>
type Footage = Extract<VideoClip, { kind: 'video' }>

function withCaptionTimings(clip: Footage, timings: VideoCaptionTiming[]): Footage {
  const { captionTimings: _captionTimings, ...base } = clip
  return timings.length ? { ...base, captionTimings: timings } : base
}

function sameSourceRange(first: SourceRange, second: SourceRange) {
  return first.sourceInFrame === second.sourceInFrame && first.sourceOutFrame === second.sourceOutFrame
}

function visibleCaption(clip: Footage, timing: SourceRange): SourceRange | undefined {
  const sourceInFrame = Math.max(clip.sourceInFrame, timing.sourceInFrame)
  const sourceOutFrame = Math.min(clip.sourceOutFrame, timing.sourceOutFrame)
  if (sourceOutFrame > sourceInFrame) return { sourceInFrame, sourceOutFrame }
  return undefined
}

function mergeCaptionTimings(project: VideoProject, left: Footage, right: Footage): VideoCaptionTiming[] | null {
  const leftTimings = new Map(left.captionTimings?.map((timing) => [timing.captionId, timing]))
  const rightTimings = new Map(right.captionTimings?.map((timing) => [timing.captionId, timing]))
  const merged = { ...left, sourceOutFrame: right.sourceOutFrame }
  const timings: VideoCaptionTiming[] = []
  for (const caption of project.captions ?? []) {
    const first = leftTimings.get(caption.id)
    const second = rightTimings.get(caption.id)
    if (!first && !second) continue
    const visibleLeft = visibleCaption(left, first ?? caption)
    const visibleRight = visibleCaption(right, second ?? caption)
    if (visibleLeft && visibleRight && visibleLeft.sourceOutFrame !== visibleRight.sourceInFrame) return null
    const visible = visibleLeft && visibleRight
      ? { sourceInFrame: visibleLeft.sourceInFrame, sourceOutFrame: visibleRight.sourceOutFrame }
      : visibleLeft ?? visibleRight
    // Prefer retaining an existing source range, including its currently trimmed edges.
    const timing = [caption, first, second].find((candidate) => {
      if (!candidate) return false
      const result = visibleCaption(merged, candidate)
      return visible && result ? sameSourceRange(visible, result) : !visible && !result
    }) ?? visible
    if (!timing) return null
    if (!sameSourceRange(timing, caption)) timings.push({
      captionId: caption.id, sourceInFrame: timing.sourceInFrame, sourceOutFrame: timing.sourceOutFrame,
    })
  }
  return timings
}

function mergeableVideoClips(project: VideoProject, leftClipId: string, rightClipId: string) {
  const index = project.clips.findIndex(({ id }) => id === leftClipId)
  const left = project.clips[index]
  const right = project.clips[index + 1]
  if (!left || !right || right.id !== rightClipId || left.kind !== right.kind ||
    left.assetRef !== right.assetRef || left.muted !== right.muted || left.sourceOutFrame !== right.sourceInFrame)
    return null
  const merged = { ...left, sourceOutFrame: right.sourceOutFrame }
  if (left.kind !== 'video' || right.kind !== 'video') return { index, merged }
  if (left.sourceDurationFrames !== right.sourceDurationFrames) return null
  if (!left.captionTimings?.length && !right.captionTimings?.length) return { index, merged }
  const timings = mergeCaptionTimings(project, left, right)
  if (!timings) return null
  return { index, merged: withCaptionTimings({ ...left, sourceOutFrame: right.sourceOutFrame }, timings) }
}

/** The two consecutive clips must represent one uninterrupted source range. */
export function canMergeVideoClips(project: VideoProject, leftClipId: string, rightClipId: string): boolean {
  return mergeableVideoClips(project, leftClipId, rightClipId) !== null
}

function applyVideoEdit(project: VideoProject, op: VideoEditOp): VideoEditResult {
  if (op.op === 'setAspect') return done(project.aspect === op.aspect ? project : { ...project, aspect: op.aspect })
  if (op.op === 'addMedia') {
    const media = getVideoMedia(project)
    if (media.some(({ assetRef }) => assetRef === op.media.assetRef)) return done(project)
    return done({ ...project, media: [...media, op.media] })
  }
  if (op.op === 'removeMedia') {
    if (project.clips.some(({ assetRef }) => assetRef === op.assetRef))
      return fail('Remove the clips that use this media before removing it from the gallery')
    if (project.audio?.assetRef === op.assetRef)
      return fail('Remove this media from the audio track before removing it from the gallery')
    const media = project.media?.filter(({ assetRef }) => assetRef !== op.assetRef)
    if (!media || media.length === project.media?.length) return fail('This media is not in the gallery')
    return done({
      ...project,
      media,
      ...(project.captions && { captions: project.captions.filter(({ assetRef }) => assetRef !== op.assetRef) }),
    })
  }
  if (op.op === 'addCaption') return done({ ...project, captions: [...(project.captions ?? []), op.caption] })
  if (op.op === 'addCaptions') {
    if (op.captions.some(({ assetRef }) => assetRef !== op.assetRef))
      return fail('All generated captions must refer to the chosen video source')
    if (project.captions?.some(({ assetRef }) => assetRef === op.assetRef))
      return fail('This source already has captions. Edit them before generating a new transcript.')
    return done({ ...project, captions: [...(project.captions ?? []), ...op.captions] })
  }
  if (op.op === 'updateCaption' || op.op === 'removeCaption') {
    const caption = project.captions?.find(({ id }) => id === op.captionId)
    if (!caption || !project.captions) return fail(`No caption with ID ${op.captionId}`)
    if (op.op === 'removeCaption') return done({
      ...project,
      captions: project.captions.filter(({ id }) => id !== caption.id),
      clips: project.clips.map((clip) => clip.kind === 'video' && clip.captionTimings?.some(({ captionId }) => captionId === caption.id)
        ? withCaptionTimings(clip, clip.captionTimings.filter(({ captionId }) => captionId !== caption.id))
        : clip),
    })
    if (op.clipId) {
      const clip = project.clips.find(({ id }) => id === op.clipId)
      if (clip?.kind !== 'video' || clip.assetRef !== caption.assetRef) return fail('Choose a clip that uses this caption’s source')
      const previous = clip.captionTimings?.find(({ captionId }) => captionId === caption.id) ?? caption
      const timing = {
        captionId: caption.id,
        sourceInFrame: op.sourceInFrame ?? previous.sourceInFrame,
        sourceOutFrame: op.sourceOutFrame ?? previous.sourceOutFrame,
      }
      const text = op.text ?? caption.text
      if (sameSourceRange(timing, previous) && text === caption.text) return done(project)
      const timings = clip.captionTimings?.filter(({ captionId }) => captionId !== caption.id) ?? []
      if (!sameSourceRange(timing, caption)) timings.push(timing)
      return done({
        ...project,
        captions: text === caption.text ? project.captions : project.captions.map((entry) => entry === caption ? { ...caption, text } : entry),
        clips: sameSourceRange(timing, previous) ? project.clips
          : project.clips.map((entry) => entry === clip ? withCaptionTimings(clip, timings) : entry),
      })
    }
    const next = {
      ...caption,
      text: op.text ?? caption.text,
      sourceInFrame: op.sourceInFrame ?? caption.sourceInFrame,
      sourceOutFrame: op.sourceOutFrame ?? caption.sourceOutFrame,
    }
    return done({ ...project, captions: project.captions.map((entry) => entry === caption ? next : entry) })
  }
  if (op.op === 'setAudioTrack') {
    if (project.audio) return fail('Remove the current audio track before adding another')
    return done({ ...project, audio: op.track })
  }
  if (op.op === 'updateAudioTrack' || op.op === 'removeAudioTrack') {
    const track = project.audio
    if (track?.id !== op.audioId) return fail(`No audio track with ID ${op.audioId}`)
    if (op.op === 'removeAudioTrack') {
      const { audio: _audio, ...rest } = project
      return done({ ...rest, media: getVideoMedia(project) })
    }
    return done({ ...project, audio: {
      ...track,
      sourceInFrame: op.sourceInFrame ?? track.sourceInFrame,
      sourceOutFrame: op.sourceOutFrame ?? track.sourceOutFrame,
      startFrame: op.startFrame ?? track.startFrame,
      volume: op.volume ?? track.volume,
      fadeInFrames: op.fadeInFrames ?? track.fadeInFrames,
      fadeOutFrames: op.fadeOutFrames ?? track.fadeOutFrames,
    } })
  }
  if (op.op === 'addTitle') return done({ ...project, titles: [...project.titles, op.title] })
  if (op.op === 'updateTitle' || op.op === 'removeTitle') {
    const title = project.titles.find(({ id }) => id === op.titleId)
    if (!title) return fail(`No title with ID ${op.titleId}`)
    if (op.op === 'removeTitle') return done({ ...project, titles: project.titles.filter(({ id }) => id !== title.id) })

    const { animation: previousAnimation, style: previousStyle, ...base } = title
    const animation = op.animation === undefined ? previousAnimation : op.animation
    const effectiveStyle = getVideoTitleStyle(title)
    const styleChanges = Object.entries(op.style ?? {}).filter(([key, value]) =>
      value !== undefined && value !== effectiveStyle[key as keyof VideoTitleStyle])
    const style = op.style === null ? undefined
      : styleChanges.length ? { ...previousStyle, ...Object.fromEntries(styleChanges) } : previousStyle
    const next = {
      ...base,
      text: op.text ?? title.text,
      startFrame: op.startFrame ?? title.startFrame,
      endFrame: op.endFrame ?? title.endFrame,
      ...(animation ? { animation } : {}),
      ...(style ? { style } : {}),
    }
    if (next.text === title.text && next.startFrame === title.startFrame && next.endFrame === title.endFrame &&
      next.animation === previousAnimation && style === previousStyle)
      return done(project)
    return done({ ...project, titles: project.titles.map((entry) => entry === title ? next : entry) })
  }

  if (op.op === 'addClip') {
    const clips = insertClip(project.clips, op.clip, op.beforeClipId)
    return clips ? done({ ...project, clips }) : fail(`No clip with ID ${op.beforeClipId}`)
  }

  if (op.op === 'mergeClips') {
    const pair = mergeableVideoClips(project, op.leftClipId, op.rightClipId)
    if (!pair) return fail('Choose neighboring clips with continuous footage from the same source, matching audio settings, and compatible caption timing')
    const { index, merged } = pair
    const clips = [...project.clips]
    clips.splice(index, 2, merged)
    return done({ ...project, clips })
  }

  const clipIndex = project.clips.findIndex(({ id }) => id === op.clipId)
  const clip = project.clips[clipIndex]
  if (!clip) return fail(`No clip with ID ${op.clipId}`)
  if (op.op === 'moveClip') {
    const nextClip = project.clips[clipIndex + 1] ?? null
    if (op.beforeClipId === clip.id || op.beforeClipId === (nextClip?.id ?? null)) return done(project)
    const otherClips = project.clips.filter(({ id }) => id !== clip.id)
    const clips = insertClip(otherClips, clip, op.beforeClipId)
    return clips ? done({ ...project, clips }) : fail(`No clip with ID ${op.beforeClipId}`)
  }

  const clips = [...project.clips]
  switch (op.op) {
    case 'trimClip':
      if (clip.sourceInFrame === op.sourceInFrame && clip.sourceOutFrame === op.sourceOutFrame) return done(project)
      clips[clipIndex] = { ...clip, sourceInFrame: op.sourceInFrame, sourceOutFrame: op.sourceOutFrame }
      break
    case 'splitClip': {
      const timedClip = getVideoTimeline(project).clips[clipIndex]!
      if (op.atFrame <= timedClip.startFrame || op.atFrame >= timedClip.endFrame)
        return fail('Split inside the clip, away from its ends')
      const sourceFrame = clip.sourceInFrame + (op.atFrame - timedClip.startFrame)
      clips.splice(clipIndex, 1,
        { ...clip, sourceOutFrame: sourceFrame },
        { ...clip, id: op.newClipId, sourceInFrame: sourceFrame, sourceClipId: clip.sourceClipId ?? clip.id },
      )
      break
    }
    case 'removeClip':
      clips.splice(clipIndex, 1)
      return done({ ...project, media: getVideoMedia(project), clips })
    case 'setClipMuted':
      if (clip.kind !== 'video') return fail('Only video clips have audio')
      if (clip.muted === op.muted) return done(project)
      clips[clipIndex] = { ...clip, muted: op.muted }
      break
  }
  return done({ ...project, clips })
}

/** Validate and apply a batch in order. A refused batch returns no partial project. */
export function applyVideoEditOps(project: VideoProject, input: unknown): VideoEditResult {
  const ops = videoEditOpsSchema.safeParse(input)
  if (!ops.success) return fail(issueSummary(ops.error.issues))

  let next = project
  for (const [index, op] of ops.data.entries()) {
    const result = applyVideoEdit(next, op)
    if (!result.ok) return fail(`Edit ${index + 1}: ${result.error}`)
    if (result.project === next) continue
    const validated = videoProjectSchema.safeParse(result.project)
    if (!validated.success) return fail(`Edit ${index + 1}: ${issueSummary(validated.error.issues)}`)
    next = result.project
  }
  return done(next)
}
