import { z } from 'zod/v4'

import { ARTIFACT_ASSET_REF_PATTERN, ARTIFACT_TITLE_MAX_CHARS } from '../artifacts'
import type { VideoArtifactSelection, VideoCommentAnchor, VideoTimelineRange } from './video-targets'

export const VIDEO_FPS = 30
export const VIDEO_MAX_FRAMES = 120 * VIDEO_FPS
export const VIDEO_MAX_CLIPS = 100
export const VIDEO_MAX_TITLES = 100
export const VIDEO_MAX_CAPTIONS = 600
export const VIDEO_MAX_MEDIA = 120
export const VIDEO_DIMENSIONS = {
  landscape: { width: 1920, height: 1080 },
  portrait: { width: 1080, height: 1920 },
  square: { width: 1080, height: 1080 },
} as const

export const videoAspectSchema = z.enum(['landscape', 'portrait', 'square'])
export const videoIdSchema = z.string().min(1).max(64).regex(/^[A-Za-z0-9_-]+$/)
export const videoFrameSchema = z.number().int().min(0).max(VIDEO_MAX_FRAMES)
export const videoSourceFrameSchema = z.number().int().min(0).max(Number.MAX_SAFE_INTEGER)
export const videoTitleTextSchema = z.string().min(1).max(300).refine((value) => value.trim().length > 0, 'Enter title text')
export const videoAssetRefSchema = z.string().regex(ARTIFACT_ASSET_REF_PATTERN)

const mediaFields = {
  name: z.string().min(1).max(ARTIFACT_TITLE_MAX_CHARS).refine((value) => value.trim().length > 0, 'Enter a media name'),
  assetRef: videoAssetRefSchema,
}
const videoMediaFields = { kind: z.literal('video'), sourceDurationFrames: videoSourceFrameSchema.min(1) }
const imageMediaFields = { kind: z.literal('image') }
const audioMediaFields = { kind: z.literal('audio'), sourceDurationFrames: videoSourceFrameSchema.min(1) }

export const videoMediaSchema = z.discriminatedUnion('kind', [
  z.strictObject({ ...mediaFields, ...videoMediaFields }),
  z.strictObject({ ...mediaFields, ...imageMediaFields }),
  z.strictObject({ ...mediaFields, ...audioMediaFields }),
])

const videoCaptionTimingSchema = z.strictObject({
  captionId: videoIdSchema,
  sourceInFrame: videoSourceFrameSchema,
  sourceOutFrame: videoSourceFrameSchema,
})

const clipFields = {
  ...mediaFields,
  id: videoIdSchema,
  /** The first placement of this source, inherited by pieces created with Split. */
  sourceClipId: videoIdSchema.optional(),
  sourceInFrame: videoSourceFrameSchema,
  sourceOutFrame: videoSourceFrameSchema,
  muted: z.boolean(),
}

export const videoClipSchema = z.discriminatedUnion('kind', [
  z.strictObject({ ...clipFields, ...videoMediaFields, captionTimings: z.array(videoCaptionTimingSchema).max(VIDEO_MAX_CAPTIONS).optional() }),
  z.strictObject({ ...clipFields, ...imageMediaFields }),
])

export const videoTitleAnimationSchema = z.enum(['fade', 'slide-in'])
export const videoTitleStyleSchema = z.strictObject({
  fontSize: z.number().min(1).max(12).optional(),
  fontWeight: z.literal([400, 500, 600, 700, 800, 900]).optional(),
  color: z.string().regex(/^#[0-9a-f]{6}$/i, 'Choose a six-digit hex color').optional(),
  align: z.enum(['left', 'center', 'right']).optional(),
  placement: z.enum(['center', 'lower-third']).optional(),
})
export const videoTitleSchema = z.strictObject({
  id: videoIdSchema,
  text: videoTitleTextSchema,
  startFrame: videoFrameSchema,
  endFrame: videoFrameSchema,
  animation: videoTitleAnimationSchema.optional(),
  style: videoTitleStyleSchema.optional(),
})

export const videoCaptionSchema = z.strictObject({
  id: videoIdSchema,
  assetRef: videoAssetRefSchema,
  text: videoTitleTextSchema,
  sourceInFrame: videoSourceFrameSchema,
  sourceOutFrame: videoSourceFrameSchema,
})

export const videoAudioVolumeSchema = z.number().min(0).max(1)
export const videoAudioTrackSchema = z.strictObject({
  ...mediaFields,
  id: videoIdSchema,
  sourceDurationFrames: videoSourceFrameSchema.min(1),
  sourceInFrame: videoSourceFrameSchema,
  sourceOutFrame: videoSourceFrameSchema,
  startFrame: videoFrameSchema,
  volume: videoAudioVolumeSchema,
  fadeInFrames: videoFrameSchema,
  fadeOutFrames: videoFrameSchema,
})

export const videoProjectSchema = z.strictObject({
  version: z.literal(1),
  title: z.string().trim().min(1).max(ARTIFACT_TITLE_MAX_CHARS),
  fps: z.literal(VIDEO_FPS),
  aspect: videoAspectSchema,
  media: z.array(videoMediaSchema).max(VIDEO_MAX_MEDIA).optional(),
  clips: z.array(videoClipSchema).max(VIDEO_MAX_CLIPS),
  titles: z.array(videoTitleSchema).max(VIDEO_MAX_TITLES),
  captions: z.array(videoCaptionSchema).max(VIDEO_MAX_CAPTIONS).optional(),
  audio: videoAudioTrackSchema.optional(),
}).superRefine((project, ctx) => {
  const assetRefs = new Set<string>()
  const videoSources = new Map<string, number>()
  project.media?.forEach(({ assetRef }, index) => {
    if (assetRefs.has(assetRef)) ctx.addIssue({ code: 'custom', path: ['media', index, 'assetRef'], message: 'Each asset appears in the gallery once' })
    assetRefs.add(assetRef)
  })
  for (const entry of project.media ?? []) {
    if (entry.kind === 'video') videoSources.set(entry.assetRef, entry.sourceDurationFrames)
  }
  const ids = new Set<string>()
  let primaryDuration = 0
  project.clips.forEach((clip, index) => {
    if (ids.has(clip.id)) ctx.addIssue({ code: 'custom', path: ['clips', index, 'id'], message: 'Timeline IDs must be unique' })
    ids.add(clip.id)
    assetRefs.add(clip.assetRef)
    if (clip.sourceOutFrame <= clip.sourceInFrame)
      ctx.addIssue({ code: 'custom', path: ['clips', index, 'sourceOutFrame'], message: 'A clip must contain at least one frame' })
    if (clip.kind === 'video') {
      if (clip.sourceOutFrame > clip.sourceDurationFrames)
        ctx.addIssue({ code: 'custom', path: ['clips', index, 'sourceOutFrame'], message: 'The clip extends beyond its source' })
      videoSources.set(clip.assetRef, Math.max(videoSources.get(clip.assetRef) ?? 0, clip.sourceDurationFrames))
    }
    primaryDuration += Math.max(0, clip.sourceOutFrame - clip.sourceInFrame)
  })
  if (primaryDuration > VIDEO_MAX_FRAMES)
    ctx.addIssue({ code: 'custom', path: ['clips'], message: 'The timeline may be at most 120 seconds' })
  project.titles.forEach((title, index) => {
    if (ids.has(title.id)) ctx.addIssue({ code: 'custom', path: ['titles', index, 'id'], message: 'Timeline IDs must be unique' })
    ids.add(title.id)
    if (title.endFrame <= title.startFrame)
      ctx.addIssue({ code: 'custom', path: ['titles', index, 'endFrame'], message: 'A title must contain at least one frame' })
  })
  project.captions?.forEach((caption, index) => {
    if (ids.has(caption.id)) ctx.addIssue({ code: 'custom', path: ['captions', index, 'id'], message: 'Timeline IDs must be unique' })
    ids.add(caption.id)
    const duration = videoSources.get(caption.assetRef)
    if (duration === undefined)
      ctx.addIssue({ code: 'custom', path: ['captions', index, 'assetRef'], message: 'Caption an imported video source' })
    if (caption.sourceOutFrame <= caption.sourceInFrame || (duration !== undefined && caption.sourceOutFrame > duration))
      ctx.addIssue({ code: 'custom', path: ['captions', index, 'sourceOutFrame'], message: 'Choose a nonempty caption range within the source' })
  })
  const captionsById = new Map(project.captions?.map((caption) => [caption.id, caption]))
  project.clips.forEach((clip, clipIndex) => {
    if (clip.kind !== 'video' || !clip.captionTimings) return
    const captionIds = new Set<string>()
    clip.captionTimings.forEach((timing, timingIndex) => {
      const path = ['clips', clipIndex, 'captionTimings', timingIndex]
      if (captionIds.has(timing.captionId) || captionsById.get(timing.captionId)?.assetRef !== clip.assetRef)
        ctx.addIssue({ code: 'custom', path, message: 'Choose a unique caption from this clip’s source' })
      captionIds.add(timing.captionId)
      if (timing.sourceOutFrame <= timing.sourceInFrame || timing.sourceOutFrame > clip.sourceDurationFrames)
        ctx.addIssue({ code: 'custom', path, message: 'Choose a nonempty caption range within the source' })
    })
  })
  if (project.audio) {
    const track = project.audio
    if (ids.has(track.id)) ctx.addIssue({ code: 'custom', path: ['audio', 'id'], message: 'Timeline IDs must be unique' })
    assetRefs.add(track.assetRef)
    const duration = track.sourceOutFrame - track.sourceInFrame
    if (duration <= 0 || track.sourceOutFrame > track.sourceDurationFrames)
      ctx.addIssue({ code: 'custom', path: ['audio', 'sourceOutFrame'], message: 'Choose a nonempty audio range within the source' })
    if (track.startFrame + duration > VIDEO_MAX_FRAMES)
      ctx.addIssue({ code: 'custom', path: ['audio', 'startFrame'], message: 'Audio must end within the 120-second timeline' })
    if (track.fadeInFrames + track.fadeOutFrames > duration)
      ctx.addIssue({ code: 'custom', path: ['audio', 'fadeOutFrames'], message: 'Audio fades must fit inside the trimmed track' })
  }
  if (assetRefs.size > VIDEO_MAX_MEDIA)
    ctx.addIssue({ code: 'custom', path: ['media'], message: `A video project may use up to ${VIDEO_MAX_MEDIA} media files` })
})

export type VideoClip = z.infer<typeof videoClipSchema>
export type VideoTitle = z.infer<typeof videoTitleSchema>
export type VideoTitleStyle = z.infer<typeof videoTitleStyleSchema>
export type VideoCaption = z.infer<typeof videoCaptionSchema>
export type VideoAudioTrack = z.infer<typeof videoAudioTrackSchema>
export type VideoMedia = z.infer<typeof videoMediaSchema>
export type VideoProject = z.infer<typeof videoProjectSchema>
export type VideoAspect = VideoProject['aspect']

export const VIDEO_TITLE_DEFAULT_STYLE = {
  fontSize: 4,
  fontWeight: 700,
  color: '#ffffff',
  align: 'center',
  placement: 'center',
} as const satisfies Required<VideoTitleStyle>

/** Fill in the typography and placement used by titles saved before these controls existed. */
export function getVideoTitleStyle({ style }: VideoTitle) {
  return {
    fontSize: style?.fontSize ?? VIDEO_TITLE_DEFAULT_STYLE.fontSize,
    fontWeight: style?.fontWeight ?? VIDEO_TITLE_DEFAULT_STYLE.fontWeight,
    color: style?.color ?? VIDEO_TITLE_DEFAULT_STYLE.color,
    align: style?.align ?? VIDEO_TITLE_DEFAULT_STYLE.align,
    placement: style?.placement ?? VIDEO_TITLE_DEFAULT_STYLE.placement,
  }
}

export const EMPTY_VIDEO_PROJECT: VideoProject = {
  version: 1,
  title: 'Untitled video',
  fps: VIDEO_FPS,
  aspect: 'landscape',
  clips: [],
  titles: [],
}

/** Imported media persists apart from the timeline. Older projects can derive entries from their clips. */
export function getVideoMedia(project: VideoProject): VideoMedia[] {
  const media = new Map((project.media ?? []).map((entry) => [entry.assetRef, entry]))
  for (const clip of project.clips) {
    if (media.has(clip.assetRef)) continue
    const { assetRef, name, kind } = clip
    media.set(assetRef, kind === 'video'
      ? { assetRef, name, kind, sourceDurationFrames: clip.sourceDurationFrames }
      : { assetRef, name, kind })
  }
  if (project.audio && !media.has(project.audio.assetRef)) {
    const { assetRef, name, sourceDurationFrames } = project.audio
    media.set(assetRef, { kind: 'audio', assetRef, name, sourceDurationFrames })
  }
  return [...media.values()]
}

export type VideoTimelineClip = { clip: VideoClip; startFrame: number; endFrame: number }
export type VideoCaptionTiming = z.infer<typeof videoCaptionTimingSchema>
export type VideoTimelineCaption = VideoTimelineRange & {
  caption: VideoCaption
  timing?: VideoCaptionTiming
  clipId: string
  sourceClipId: string
  sourceInFrame: number
  sourceOutFrame: number
}
export type VideoTimelineAudio = VideoTimelineRange & { track: VideoAudioTrack }
export type VideoTimeline = {
  clips: VideoTimelineClip[]
  titles: readonly VideoTitle[]
  captions: VideoTimelineCaption[]
  audio: VideoTimelineAudio | null
  durationFrames: number
}

/** Clips run in array order without gaps. Titles keep their project times across clip edits. */
export function getVideoTimeline(project: VideoProject): VideoTimeline {
  const captionsBySource = new Map<string, VideoCaption[]>()
  for (const caption of project.captions ?? []) {
    const matches = captionsBySource.get(caption.assetRef)
    if (matches) matches.push(caption)
    else captionsBySource.set(caption.assetRef, [caption])
  }
  const captions: VideoTimelineCaption[] = []
  let cursor = 0
  const clips = project.clips.map((clip) => {
    const startFrame = cursor
    cursor += clip.sourceOutFrame - clip.sourceInFrame
    if (clip.kind === 'video') {
      const clipTimings = clip.captionTimings && new Map(clip.captionTimings.map((timing) => [timing.captionId, timing]))
      for (const caption of captionsBySource.get(clip.assetRef) ?? []) {
        const timing = clipTimings?.get(caption.id)
        const sourceInFrame = Math.max((timing ?? caption).sourceInFrame, clip.sourceInFrame)
        const sourceOutFrame = Math.min((timing ?? caption).sourceOutFrame, clip.sourceOutFrame)
        if (sourceInFrame >= sourceOutFrame) continue
        captions.push({
          caption, timing, clipId: clip.id, sourceClipId: clip.sourceClipId ?? clip.id, sourceInFrame, sourceOutFrame,
          startFrame: startFrame + (sourceInFrame - clip.sourceInFrame),
          endFrame: startFrame + (sourceOutFrame - clip.sourceInFrame),
        })
      }
    }
    return { clip, startFrame, endFrame: cursor }
  })
  captions.sort((a, b) => a.startFrame - b.startFrame)
  const audio = project.audio ? {
    track: project.audio,
    startFrame: project.audio.startFrame,
    endFrame: project.audio.startFrame + (project.audio.sourceOutFrame - project.audio.sourceInFrame),
  } : null
  const durationFrames = project.titles.reduce((end, title) => Math.max(end, title.endFrame), Math.max(cursor, audio?.endFrame ?? 0))
  return { clips, titles: project.titles, captions, audio, durationFrames }
}

export type ResolvedVideoCommentAnchor =
  | { status: 'attached'; frame: number; range?: VideoTimelineRange; clipId?: string; titleId?: string;
      captionId?: string; captionClipId?: string; audioId?: string }
  | { status: 'detached' }

const isFrameIn = (frame: number | undefined, start: number, end: number): frame is number =>
  frame !== undefined && Number.isSafeInteger(frame) && frame >= start && frame < end

/** Resolve against the current timeline. Never jump to unrelated footage after a target disappears. */
export function resolveVideoCommentAnchor(project: VideoProject, anchor: VideoCommentAnchor): ResolvedVideoCommentAnchor {
  const timeline = getVideoTimeline(project)
  if (anchor.captionId) {
    const candidates = timeline.captions.filter((item) =>
      item.caption.id === anchor.captionId &&
      (!anchor.captionSourceClipId || item.sourceClipId === anchor.captionSourceClipId) &&
      (anchor.captionSourceFrame === undefined || isFrameIn(anchor.captionSourceFrame, item.sourceInFrame, item.sourceOutFrame)),
    )
    const exact = candidates.find(({ clipId }) => clipId === anchor.captionClipId)
    const single = candidates.length === 1 && (!anchor.captionClipId || anchor.captionSourceClipId) ? candidates[0] : undefined
    const segment = exact ?? single
    return segment ? {
      status: 'attached', captionId: anchor.captionId, captionClipId: segment.clipId,
      frame: segment.startFrame + ((anchor.captionSourceFrame ?? segment.sourceInFrame) - segment.sourceInFrame),
    } : { status: 'detached' }
  }
  if (anchor.audioId) {
    const audio = timeline.audio
    if (!audio || audio.track.id !== anchor.audioId) return { status: 'detached' }
    const sourceFrame = anchor.audioSourceFrame ?? audio.track.sourceInFrame
    return isFrameIn(sourceFrame, audio.track.sourceInFrame, audio.track.sourceOutFrame)
      ? { status: 'attached', frame: audio.startFrame + (sourceFrame - audio.track.sourceInFrame), audioId: anchor.audioId }
      : { status: 'detached' }
  }
  if (anchor.clipId) {
    const clip = timeline.clips.find(({ clip }) => clip.id === anchor.clipId)
    if (!clip) return { status: 'detached' }
    if (anchor.clipSourceFrame !== undefined) {
      if (!isFrameIn(anchor.clipSourceFrame, clip.clip.sourceInFrame, clip.clip.sourceOutFrame)) return { status: 'detached' }
      const frame = clip.startFrame + (anchor.clipSourceFrame - clip.clip.sourceInFrame)
      return { status: 'attached', frame, clipId: clip.clip.id }
    }
    if (anchor.clipOffsetFrame !== undefined) {
      const frame = clip.startFrame + anchor.clipOffsetFrame
      return isFrameIn(frame, clip.startFrame, clip.endFrame)
        ? { status: 'attached', frame, clipId: clip.clip.id }
        : { status: 'detached' }
    }
    // Older comments saved only an absolute frame. Keep it when it still lands in this clip.
    const frame = isFrameIn(anchor.frame, clip.startFrame, clip.endFrame)
      ? anchor.frame : clip.startFrame
    return { status: 'attached', frame, clipId: clip.clip.id }
  }
  if (anchor.titleId) {
    const title = timeline.titles.find(({ id }) => id === anchor.titleId)
    return title
      ? { status: 'attached', frame: title.startFrame, titleId: title.id }
      : { status: 'detached' }
  }
  if (anchor.range) {
    const { startFrame, endFrame } = anchor.range
    return isFrameIn(startFrame, 0, endFrame) && Number.isSafeInteger(endFrame) && endFrame <= timeline.durationFrames
      ? { status: 'attached', frame: startFrame, range: anchor.range }
      : { status: 'detached' }
  }
  const frame = anchor.frame
  return isFrameIn(frame, 0, timeline.durationFrames)
    ? { status: 'attached', frame }
    : { status: 'detached' }
}

/** Freeze the current target when opening a comment composer. A range overrides the playhead. */
export function videoCommentAnchorForSelection(project: VideoProject, selection: VideoArtifactSelection): VideoCommentAnchor | null {
  const { range, clipId, titleId, captionId, captionClipId, audioId, playheadFrame } = selection
  if (range) {
    const anchor: VideoCommentAnchor = { kind: 'video', range }
    return resolveVideoCommentAnchor(project, anchor).status === 'attached' ? anchor : null
  }
  if (captionId) {
    const candidates = getVideoTimeline(project).captions.filter((item) =>
      item.caption.id === captionId && (!captionClipId || item.clipId === captionClipId))
    const segment = candidates.find(({ startFrame, endFrame }) => isFrameIn(playheadFrame, startFrame, endFrame)) ??
      (candidates.length === 1 ? candidates[0] : undefined)
    if (!segment) return null
    const offset = isFrameIn(playheadFrame, segment.startFrame, segment.endFrame) ? playheadFrame - segment.startFrame : 0
    return {
      kind: 'video', captionId, captionClipId: segment.clipId, captionSourceClipId: segment.sourceClipId,
      captionSourceFrame: segment.sourceInFrame + offset,
    }
  }
  if (audioId) {
    const audio = getVideoTimeline(project).audio
    if (!audio || audio.track.id !== audioId) return null
    const offset = isFrameIn(playheadFrame, audio.startFrame, audio.endFrame) ? playheadFrame - audio.startFrame : 0
    return { kind: 'video', audioId, audioSourceFrame: audio.track.sourceInFrame + offset }
  }
  if (clipId) {
    const clip = getVideoTimeline(project).clips.find(({ clip }) => clip.id === clipId)
    if (!clip) return null
    const frame = isFrameIn(playheadFrame, clip.startFrame, clip.endFrame)
      ? playheadFrame : clip.startFrame
    const clipOffsetFrame = frame - clip.startFrame
    return { kind: 'video', clipId, frame, clipOffsetFrame, clipSourceFrame: clip.clip.sourceInFrame + clipOffsetFrame }
  }
  const anchor: VideoCommentAnchor = titleId ? { kind: 'video', titleId } : { kind: 'video', frame: playheadFrame }
  return resolveVideoCommentAnchor(project, anchor).status === 'attached' ? anchor : null
}

export type VideoFrame = {
  clip: VideoClip | null
  sourceFrame: number | null
  /** Paint in this order, with the newest layer drawn last. */
  titles: VideoTitle[]
  captions: VideoTimelineCaption[]
  audio: { track: VideoAudioTrack; sourceFrame: number; gain: number } | null
}

/** Gain on the project's frame clock, including silent time outside the audio layer. */
export function getVideoAudioGain(track: VideoAudioTrack, timelineFrame: number): number {
  const frame = timelineFrame - track.startFrame
  const duration = track.sourceOutFrame - track.sourceInFrame
  if (frame < 0 || frame >= duration) return 0
  return track.volume * Math.min(1,
    track.fadeInFrames ? frame / track.fadeInFrames : 1,
    track.fadeOutFrames ? (duration - frame) / track.fadeOutFrames : 1)
}

/** Fade in and out over up to eight frames per side. Older titles are fully opaque. */
export function getVideoTitleOpacity(title: VideoTitle, timelineFrame: number): number {
  if (timelineFrame < title.startFrame || timelineFrame >= title.endFrame) return 0
  const duration = title.endFrame - title.startFrame
  if (title.animation !== 'fade' || duration <= 2) return 1
  const fade = Math.min(8, (duration - 1) / 2)
  return Math.min(1, (timelineFrame - title.startFrame) / fade, (title.endFrame - 1 - timelineFrame) / fade)
}

/** Slide up from 12% below the final placement, settling within the title's visible frames. */
export function getVideoTitleSlideOffset(title: VideoTitle, timelineFrame: number): number {
  if (title.animation !== 'slide-in' || !isFrameIn(timelineFrame, title.startFrame, title.endFrame)) return 0
  const travelFrames = Math.min(12, title.endFrame - title.startFrame - 1)
  if (travelFrames === 0) return 0
  const remaining = Math.max(0, 1 - (timelineFrame - title.startFrame) / travelFrames)
  return 0.12 * remaining ** 3
}

/** Evaluate a frame at its exact integer index. All media and title stops are exclusive. */
export function videoFrameAt(timeline: VideoTimeline, frame: number): VideoFrame {
  if (!Number.isInteger(frame) || frame < 0 || frame >= timeline.durationFrames)
    return { clip: null, sourceFrame: null, titles: [], captions: [], audio: null }
  const active = timeline.clips.find(({ startFrame, endFrame }) => frame >= startFrame && frame < endFrame)
  const audio = timeline.audio
  return {
    clip: active?.clip ?? null,
    sourceFrame: active ? active.clip.sourceInFrame + (frame - active.startFrame) : null,
    titles: timeline.titles.filter(({ startFrame, endFrame }) => frame >= startFrame && frame < endFrame),
    captions: timeline.captions.filter(({ startFrame, endFrame }) => frame >= startFrame && frame < endFrame),
    audio: audio && isFrameIn(frame, audio.startFrame, audio.endFrame) ? {
      track: audio.track, sourceFrame: audio.track.sourceInFrame + (frame - audio.startFrame),
      gain: getVideoAudioGain(audio.track, frame),
    } : null,
  }
}

export function summarizeVideoProject(project: VideoProject): string {
  const { clips, audio, durationFrames } = getVideoTimeline(project)
  const usedRefs = new Set(project.clips.map(({ assetRef }) => assetRef))
  if (audio) usedRefs.add(audio.track.assetRef)
  const rows = [`${project.aspect}, ${project.fps} fps, ${durationFrames} frames, ${clips.length} clips, ${project.titles.length} titles, ${project.captions?.length ?? 0} captions`]
  for (const { clip, startFrame, endFrame } of clips) {
    const duration = clip.kind === 'video' ? ` of ${clip.sourceDurationFrames}` : ''
    const muted = clip.kind === 'video' && clip.muted ? ', muted' : ''
    rows.push(`Clip ${clip.id}: ${JSON.stringify(clip.name.slice(0, 80))}, ${clip.kind} ${clip.assetRef}, timeline [${startFrame}, ${endFrame}), source [${clip.sourceInFrame}, ${clip.sourceOutFrame})${duration}${muted}`)
  }
  for (const title of project.titles) {
    const animation = title.animation ? ` (${title.animation})` : ''
    const style = title.style ? `, style ${JSON.stringify(title.style)}` : ''
    rows.push(`Title ${title.id}: [${title.startFrame}, ${title.endFrame}) ${JSON.stringify(title.text.slice(0, 80))}${animation}${style}`)
  }
  if (audio) {
    const { track, startFrame, endFrame } = audio
    rows.push(`Audio ${track.id}: ${JSON.stringify(track.name.slice(0, 80))} ${track.assetRef}, timeline [${startFrame}, ${endFrame}), source [${track.sourceInFrame}, ${track.sourceOutFrame}), volume ${track.volume}, fades ${track.fadeInFrames}/${track.fadeOutFrames} frames`)
  }
  for (const entry of project.media ?? []) {
    if (usedRefs.has(entry.assetRef)) continue
    const duration = entry.kind !== 'image' ? `, ${entry.sourceDurationFrames} source frames` : ''
    rows.push(`Unused media: ${JSON.stringify(entry.name.slice(0, 80))}, ${entry.kind} ${entry.assetRef}${duration}`)
  }
  return rows.join('\n')
}

export const VIDEO_GUIDE = `
Video project v1 is { version:1, title, fps:30, aspect:"landscape"|"portrait"|"square", media?:[], clips:[], titles:[], captions?:[], audio? }.
Media gallery entries are { name, kind:"video"|"image"|"audio", assetRef:"/_asset/<uuid>" }, with sourceDurationFrames for video and audio. Gallery entries do not play until placed on the timeline.
Each clip is { id, name, kind:"video"|"image", assetRef:"/_asset/<uuid>", sourceInFrame, sourceOutFrame, muted }.
A video clip also requires sourceDurationFrames. A still uses its source range as the hold duration.
Use only real asset refs already uploaded to this artifact. Ask the user to import any footage that is missing.
Each title is { id, text, startFrame, endFrame, animation?:"fade"|"slide-in", style? }. Timeline IDs are unique across layers.
Title style has optional fontSize (1–12 percent of output width), fontWeight (400, 500, 600, 700, 800, or 900), color (six-digit hex, e.g. "#ffffff"), align ("left"|"center"|"right"), and placement ("center"|"lower-third"). Defaults are 4%, 700, white, centered alignment and centered placement.
A caption is { id, assetRef, text, sourceInFrame, sourceOutFrame }. Each use of the same source shows its captions where they intersect the clip's trimmed range. A video clip can override individual cue times with captionTimings entries { captionId, sourceInFrame, sourceOutFrame }.
The single optional audio track is { id, name, assetRef, sourceDurationFrames, sourceInFrame, sourceOutFrame, startFrame, volume, fadeInFrames, fadeOutFrames }. Volume is from 0 to 1 and fades must fit inside the trimmed audio.
Frames count from zero and ends are exclusive. The primary clips play consecutively in array order.
Titles use separate project times and can play by themselves. Overlapping titles stack in array order.
The timeline holds up to 120 seconds (3600 frames). Read the current revision and use stable IDs for edits.
Operations: addClip { clip, beforeClipId? }; trimClip { clipId, sourceInFrame, sourceOutFrame };
addMedia { media }; removeMedia { assetRef } removes a gallery source and its captions when no timeline clip or audio track uses it;
splitClip { clipId, atFrame, newClipId } with an interior timeline frame; moveClip { clipId, beforeClipId };
removeClip { clipId }; setClipMuted { clipId, muted }; addTitle { title };
updateTitle { titleId, text?, startFrame?, endFrame?, animation?, style? } merges style fields. Set animation or style to null to clear that setting. removeTitle { titleId };
addCaption { caption }; addCaptions { assetRef, captions } for a source without cues;
updateCaption { captionId, text?, sourceInFrame?, sourceOutFrame?, clipId? }; give clipId to change timing for that clip alone. Text edits still update the underlying cue. removeCaption { captionId };
setAudioTrack { track }; updateAudioTrack { audioId, sourceInFrame?, sourceOutFrame?, startFrame?, volume?, fadeInFrames?, fadeOutFrames? };
removeAudioTrack { audioId }; setAspect { aspect }.
A null beforeClipId appends. Trim, split, move and remove leave title times unchanged.
`.trim()
