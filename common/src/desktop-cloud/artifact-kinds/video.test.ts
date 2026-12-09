import { expect, test } from 'bun:test'

import {
  EMPTY_VIDEO_PROJECT,
  VIDEO_MAX_MEDIA,
  VIDEO_MAX_FRAMES,
  VIDEO_TITLE_DEFAULT_STYLE,
  getVideoAudioGain,
  getVideoMedia,
  getVideoTimeline,
  getVideoTitleOpacity,
  getVideoTitleSlideOffset,
  getVideoTitleStyle,
  resolveVideoCommentAnchor,
  videoCommentAnchorForSelection,
  videoFrameAt,
  videoProjectSchema,
  type VideoClip,
  type VideoAudioTrack,
  type VideoCaption,
  type VideoMedia,
  type VideoProject,
} from './video'
import { applyVideoEditOps, canMergeVideoClips } from './video-ops'

const assetRef = '/_asset/12345678-1234-1234-1234-123456789abc'
const clipA: VideoClip = {
  id: 'a', name: 'Opening', kind: 'video', assetRef, sourceInFrame: 40, sourceOutFrame: 130, sourceDurationFrames: 140, muted: false,
}
const clipB: VideoClip = {
  id: 'b', name: 'Photo', kind: 'image', assetRef: '/_asset/22345678-1234-1234-1234-123456789abc', sourceInFrame: 0, sourceOutFrame: 30, muted: false,
}
const spare: VideoMedia = { kind: 'image', name: 'Spare still', assetRef: '/_asset/32345678-1234-1234-1234-123456789abc' }
const intro = { id: 'intro', text: 'Opening credits', startFrame: 89, endFrame: 91 }
const outro = { id: 'outro', text: 'Closing credits', startFrame: 91, endFrame: 150 }
const sample: VideoProject = { ...EMPTY_VIDEO_PROJECT, clips: [clipA, clipB], titles: [intro, outro] }
const cue: VideoCaption = { id: 'cue', assetRef, text: 'Opening line', sourceInFrame: 50, sourceOutFrame: 80 }
const track: VideoAudioTrack = {
  id: 'music', name: 'Music', assetRef: spare.assetRef, sourceDurationFrames: 90,
  sourceInFrame: 10, sourceOutFrame: 70, startFrame: 100, volume: 0.5, fadeInFrames: 10, fadeOutFrames: 10,
}

test('a clip comment follows its source frame through reorder and trim until its footage is removed', () => {
  const anchor = videoCommentAnchorForSelection(sample, { kind: 'video', clipId: 'b', playheadFrame: 97 })!
  expect(anchor).toEqual({ kind: 'video', clipId: 'b', frame: 97, clipOffsetFrame: 7, clipSourceFrame: 7 })
  expect(resolveVideoCommentAnchor(sample, anchor)).toEqual({ status: 'attached', frame: 97, clipId: 'b' })
  const reordered = { ...sample, clips: [clipB, clipA] }
  expect(resolveVideoCommentAnchor(reordered, anchor)).toEqual({ status: 'attached', frame: 7, clipId: 'b' })
  const trimmed = { ...sample, clips: [{ ...clipB, sourceInFrame: 5 }, clipA] }
  expect(resolveVideoCommentAnchor(trimmed, anchor)).toEqual({ status: 'attached', frame: 2, clipId: 'b' })
  expect(resolveVideoCommentAnchor(trimmed, { kind: 'video', clipId: 'b', clipOffsetFrame: 7 })).toEqual({ status: 'attached', frame: 7, clipId: 'b' })
  const removedHead = { ...sample, clips: [{ ...clipB, sourceInFrame: 8 }, clipA] }
  expect(resolveVideoCommentAnchor(removedHead, anchor)).toEqual({ status: 'detached' })
  const shortened = { ...sample, clips: [clipA, { ...clipB, sourceOutFrame: 7 }] }
  expect(resolveVideoCommentAnchor(shortened, anchor)).toEqual({ status: 'detached' })
  expect(resolveVideoCommentAnchor({ ...sample, clips: [clipA] }, anchor)).toEqual({ status: 'detached' })
  expect(resolveVideoCommentAnchor(reordered, { kind: 'video', clipId: 'b', frame: 97 })).toEqual({ status: 'attached', frame: 0, clipId: 'b' })
})

test('a title follows its ID and a range stays absolute or detaches if that time was removed', () => {
  const title = videoCommentAnchorForSelection(sample, { kind: 'video', titleId: 'intro', playheadFrame: 0 })!
  expect(title).toEqual({ kind: 'video', titleId: 'intro' })
  const retimed = { ...sample, titles: [{ ...intro, startFrame: 4 }, outro] }
  expect(resolveVideoCommentAnchor(retimed, title)).toEqual({ status: 'attached', titleId: 'intro', frame: 4 })
  expect(resolveVideoCommentAnchor({ ...sample, titles: [outro] }, title)).toEqual({ status: 'detached' })
  const range = { startFrame: 90, endFrame: 150 }
  const area = videoCommentAnchorForSelection(sample, { kind: 'video', range, playheadFrame: 0 })!
  expect(resolveVideoCommentAnchor(sample, area)).toEqual({ status: 'attached', frame: 90, range })
  expect(resolveVideoCommentAnchor({ ...sample, titles: [] }, area)).toEqual({ status: 'detached' })
  expect(resolveVideoCommentAnchor(sample, { kind: 'video', frame: 150 })).toEqual({ status: 'detached' })
  expect(resolveVideoCommentAnchor(sample, { kind: 'video', frame: 0 })).toEqual({ status: 'attached', frame: 0 })
})

test('validates project limits, source bounds and native references with globally unique IDs', () => {
  expect(videoProjectSchema.safeParse(EMPTY_VIDEO_PROJECT).success).toBe(true)
  expect(videoProjectSchema.safeParse(sample).success).toBe(true)
  for (const invalid of [
    { ...sample, fps: 29.97 },
    { ...sample, clips: [{ ...clipA, assetRef: 'https://example.com/clip.mp4' }] },
    { ...sample, clips: [{ ...clipA, assetRef: '/_asset/not-a-real-id' }] },
    { ...sample, clips: [{ ...clipA, sourceOutFrame: 141 }] },
    { ...sample, clips: [{ ...clipA, sourceOutFrame: 40 }] },
    { ...sample, clips: [{ ...clipB, sourceOutFrame: VIDEO_MAX_FRAMES }, clipA] },
    { ...sample, titles: [{ ...intro, id: clipA.id }] },
    { ...sample, titles: [{ ...intro, startFrame: intro.endFrame }] },
    { ...sample, titles: [{ ...intro, endFrame: VIDEO_MAX_FRAMES + 1 }] },
    { ...sample, titles: [{ ...intro, text: ' ' }] },
  ]) expect(videoProjectSchema.safeParse(invalid).success).toBe(false)
})

test('evaluates exact source frames and independently timed titles at clip seams', () => {
  const timeline = getVideoTimeline(sample)
  expect(timeline.durationFrames).toBe(150)
  expect(timeline.clips.map(({ clip, startFrame, endFrame }) => [clip.id, startFrame, endFrame])).toEqual([
    ['a', 0, 90], ['b', 90, 120],
  ])
  const emptyLayers = { captions: [], audio: null }
  expect(videoFrameAt(timeline, 89)).toEqual({ ...emptyLayers, clip: clipA, sourceFrame: 129, titles: [intro] })
  expect(videoFrameAt(timeline, 90)).toEqual({ ...emptyLayers, clip: clipB, sourceFrame: 0, titles: [intro] })
  expect(videoFrameAt(timeline, 91)).toEqual({ ...emptyLayers, clip: clipB, sourceFrame: 1, titles: [outro] })
  expect(videoFrameAt(timeline, 120)).toEqual({ ...emptyLayers, clip: null, sourceFrame: null, titles: [outro] })
  expect(videoFrameAt(timeline, 150)).toEqual({ ...emptyLayers, clip: null, sourceFrame: null, titles: [] })
})

test('splits a trimmed source in timeline coordinates and keeps the stable left ID', () => {
  const result = applyVideoEditOps({ ...sample, clips: [clipB, clipA] }, [
    { op: 'splitClip', clipId: 'a', atFrame: 35, newClipId: 'c' },
  ])
  expect(result).toEqual({ ok: true, project: {
    ...sample,
    clips: [clipB, { ...clipA, sourceOutFrame: 45 }, { ...clipA, id: 'c', sourceInFrame: 45, sourceClipId: 'a' }],
  } })
})

test('merges a cut into its original continuous source and detaches the retired clip ID', () => {
  const split = applyVideoEditOps(sample, [{ op: 'splitClip', clipId: 'a', atFrame: 35, newClipId: 'c' }])
  if (!split.ok) throw new Error(split.error)
  const leftAnchor = videoCommentAnchorForSelection(split.project, { kind: 'video', clipId: 'a', playheadFrame: 20 })!
  const rightAnchor = videoCommentAnchorForSelection(split.project, { kind: 'video', clipId: 'c', playheadFrame: 40 })!
  const merge = { op: 'mergeClips', leftClipId: 'a', rightClipId: 'c' }
  expect(canMergeVideoClips(split.project, merge.leftClipId, merge.rightClipId)).toBe(true)

  const merged = applyVideoEditOps(split.project, [merge])
  if (!merged.ok) throw new Error(merged.error)
  expect(merged.project).toEqual(sample)
  expect(resolveVideoCommentAnchor(merged.project, leftAnchor)).toEqual({ status: 'attached', frame: 20, clipId: 'a' })
  expect(resolveVideoCommentAnchor(merged.project, rightAnchor)).toEqual({ status: 'detached' })
})

test('refuses merging clips when it would lose source or audio continuity', () => {
  const left: VideoClip = { ...clipA, sourceOutFrame: 75 }
  const right = { ...clipA, id: 'c', sourceInFrame: 75 }
  const merge = { op: 'mergeClips', leftClipId: 'a', rightClipId: 'c' }
  for (const clips of [
    [right, left],
    [left, clipB, right],
    [left, { ...right, sourceInFrame: 76 }],
    [left, { ...right, sourceInFrame: 74 }],
    [left, { ...right, assetRef: clipB.assetRef }],
    [left, { ...right, muted: true }],
    [left, { ...right, sourceDurationFrames: 141 }],
    [left, { ...clipB, id: 'c', assetRef: left.assetRef, sourceInFrame: 75, sourceOutFrame: 130 }],
  ]) {
    const project = { ...sample, clips }
    expect(canMergeVideoClips(project, merge.leftClipId, merge.rightClipId)).toBe(false)
    expect(applyVideoEditOps(project, [merge]).ok).toBe(false)
    expect(project.clips).toEqual(clips)
  }
})

test('caption cues follow source frames and an occurrence comment survives split without retargeting repeated footage', () => {
  const repeated: VideoProject = { ...sample, clips: [clipA, clipB, { ...clipA, id: 'repeat' }], captions: [cue] }
  const anchor = videoCommentAnchorForSelection(repeated, { kind: 'video', captionId: cue.id, captionClipId: clipA.id, playheadFrame: 25 })!
  expect(anchor).toEqual({ kind: 'video', captionId: cue.id, captionClipId: 'a', captionSourceClipId: 'a', captionSourceFrame: 65 })
  expect(videoCommentAnchorForSelection(repeated, { kind: 'video', captionId: cue.id })).toBeNull()
  const split = applyVideoEditOps(repeated, [
    { op: 'splitClip', clipId: 'a', atFrame: 20, newClipId: 'right' },
    { op: 'moveClip', clipId: 'right', beforeClipId: 'repeat' },
  ])
  if (!split.ok) throw new Error(split.error)
  const timeline = getVideoTimeline(split.project)
  expect(timeline.captions.map(({ clipId, startFrame, endFrame }) => [clipId, startFrame, endFrame])).toEqual([
    ['a', 10, 20], ['right', 50, 70], ['repeat', 130, 160],
  ])
  expect(videoFrameAt(timeline, 55).captions[0]?.caption.text).toBe(cue.text)
  expect(resolveVideoCommentAnchor(split.project, anchor)).toEqual({ status: 'attached', frame: 55, captionId: cue.id, captionClipId: 'right' })
  const trimmed = applyVideoEditOps(split.project, [{ op: 'trimClip', clipId: 'right', sourceInFrame: 70, sourceOutFrame: 130 }])
  if (!trimmed.ok) throw new Error(trimmed.error)
  expect(resolveVideoCommentAnchor(trimmed.project, anchor)).toEqual({ status: 'detached' })
})

test('retiming a repeated cue alters only its placement and survives serialization and clip editing', () => {
  const project = { ...sample, captions: [cue], clips: [...sample.clips, { ...clipA, id: 'repeat' }] }
  const moved = applyVideoEditOps(project, [{
    op: 'updateCaption', captionId: cue.id, clipId: 'repeat', sourceInFrame: 70, sourceOutFrame: 100,
  }])
  if (!moved.ok) throw new Error(moved.error)
  const reopened = videoProjectSchema.parse(JSON.parse(JSON.stringify(moved.project)))
  expect(reopened.captions).toEqual([cue])
  const timeline = getVideoTimeline(reopened)
  expect(timeline.captions.map(({ clipId, startFrame, endFrame }) => [clipId, startFrame, endFrame])).toEqual([
    ['a', 10, 40], ['repeat', 150, 180],
  ])
  expect([149, 150, 179, 180].map((frame) => videoFrameAt(timeline, frame).captions.length)).toEqual([0, 1, 1, 0])

  const joined = applyVideoEditOps(reopened, [
    { op: 'splitClip', clipId: 'repeat', atFrame: 160, newClipId: 'right' },
    { op: 'mergeClips', leftClipId: 'repeat', rightClipId: 'right' },
  ])
  expect(joined).toEqual({ ok: true, project: reopened })
  const edited = applyVideoEditOps(reopened, [
    { op: 'trimClip', clipId: 'repeat', sourceInFrame: 75, sourceOutFrame: 130 },
    { op: 'moveClip', clipId: 'repeat', beforeClipId: 'a' },
  ])
  if (!edited.ok) throw new Error(edited.error)
  expect(getVideoTimeline(edited.project).captions.map(({ clipId, startFrame, endFrame }) => [clipId, startFrame, endFrame])).toEqual([
    ['repeat', 0, 25], ['a', 65, 95],
  ])
  const deleted = applyVideoEditOps(edited.project, [{ op: 'removeCaption', captionId: cue.id }])
  if (!deleted.ok) throw new Error(deleted.error)
  expect(deleted.project.clips[0]).not.toHaveProperty('captionTimings')
  expect(getVideoTimeline(deleted.project).captions).toEqual([])
})

test('refuses merging a caption across a new gap that one cue cannot represent', () => {
  const split = applyVideoEditOps({ ...sample, captions: [cue] }, [
    { op: 'splitClip', clipId: 'a', atFrame: 25, newClipId: 'right' },
    { op: 'updateCaption', captionId: cue.id, clipId: 'right', sourceInFrame: 70, sourceOutFrame: 85 },
  ])
  if (!split.ok) throw new Error(split.error)
  expect(canMergeVideoClips(split.project, 'a', 'right')).toBe(false)
  expect(applyVideoEditOps(split.project, [{ op: 'mergeClips', leftClipId: 'a', rightClipId: 'right' }]).ok).toBe(false)
})

test('appends a generated transcript atomically without replacing an existing edit', () => {
  const batch = { op: 'addCaptions', assetRef, captions: [cue, { ...cue, id: 'next', sourceInFrame: 80, sourceOutFrame: 90 }] }
  expect(applyVideoEditOps(sample, [{ ...batch, captions: [cue, { ...cue, id: 'other', sourceOutFrame: 141 }] }]).ok).toBe(false)
  expect(applyVideoEditOps(sample, [{ ...batch, captions: [cue, { ...cue, id: 'other', assetRef: clipB.assetRef }] }]).ok).toBe(false)
  const generated = applyVideoEditOps(sample, [batch, { op: 'updateCaption', captionId: cue.id, text: 'Edited manually' }])
  if (!generated.ok) throw new Error(generated.error)
  expect(generated.project.captions?.map(({ text }) => text)).toEqual(['Edited manually', cue.text])
  expect(applyVideoEditOps(generated.project, [batch]).ok).toBe(false)
})

test('audio extends the timeline and keeps a source comment through offset and trims', () => {
  const added = applyVideoEditOps(sample, [{ op: 'setAudioTrack', track }])
  if (!added.ok) throw new Error(added.error)
  const timeline = getVideoTimeline(added.project)
  expect(timeline.durationFrames).toBe(160)
  expect(videoFrameAt(timeline, 100).audio).toMatchObject({ sourceFrame: 10, gain: 0 })
  expect(videoFrameAt(timeline, 105).audio).toMatchObject({ sourceFrame: 15, gain: 0.25 })
  expect(videoFrameAt(timeline, 130).audio).toMatchObject({ sourceFrame: 40, gain: 0.5 })
  expect(videoFrameAt(timeline, 155).audio).toMatchObject({ sourceFrame: 65, gain: 0.25 })
  expect(getVideoAudioGain(track, 160)).toBe(0)
  const anchor = videoCommentAnchorForSelection(added.project, { kind: 'video', audioId: track.id, playheadFrame: 115 })!
  const edited = applyVideoEditOps(added.project, [{ op: 'updateAudioTrack', audioId: track.id,
    sourceInFrame: 20, startFrame: 40, volume: 0, fadeOutFrames: undefined }])
  if (!edited.ok) throw new Error(edited.error)
  expect(resolveVideoCommentAnchor(edited.project, anchor)).toEqual({ status: 'attached', audioId: track.id, frame: 45 })
  expect(edited.project.audio?.volume).toBe(0)
  expect(edited.project.audio?.fadeOutFrames).toBe(track.fadeOutFrames)
  const removed = applyVideoEditOps(edited.project, [{ op: 'removeAudioTrack', audioId: track.id }])
  if (!removed.ok) throw new Error(removed.error)
  expect(resolveVideoCommentAnchor(removed.project, anchor)).toEqual({ status: 'detached' })
  expect(getVideoMedia(removed.project)).toContainEqual({ kind: 'audio', name: track.name, assetRef: track.assetRef, sourceDurationFrames: track.sourceDurationFrames })
  expect(applyVideoEditOps(added.project, [{ op: 'updateAudioTrack', audioId: track.id, fadeOutFrames: 51 }]).ok).toBe(false)
  expect(applyVideoEditOps(added.project, [{ op: 'updateAudioTrack', audioId: track.id, startFrame: VIDEO_MAX_FRAMES }]).ok).toBe(false)
})

test('source-relative timing subtracts first at large source offsets', () => {
  const end = Number.MAX_SAFE_INTEGER
  const project = {
    ...sample,
    clips: [clipB, { ...clipA, sourceInFrame: end - 4, sourceOutFrame: end, sourceDurationFrames: end }],
    captions: [{ ...cue, sourceInFrame: end - 3, sourceOutFrame: end }],
    audio: { ...track, sourceInFrame: end - 3, sourceOutFrame: end, sourceDurationFrames: end,
      startFrame: 101, fadeInFrames: 0, fadeOutFrames: 0 },
  }
  const timeline = getVideoTimeline(videoProjectSchema.parse(project))
  expect(timeline.captions[0]).toMatchObject({ startFrame: 31, endFrame: 34 })
  expect(timeline.audio?.endFrame).toBe(104)
  expect(videoFrameAt(timeline, 103).audio?.sourceFrame).toBe(end - 1)
  expect(resolveVideoCommentAnchor(project, { kind: 'video', audioId: track.id, audioSourceFrame: end - 1 }))
    .toEqual({ status: 'attached', audioId: track.id, frame: 103 })
})

test('animated titles use a shared opacity envelope and can return to static', () => {
  const animated = applyVideoEditOps(sample, [{ op: 'updateTitle', titleId: outro.id, animation: 'fade' }])
  if (!animated.ok) throw new Error(animated.error)
  const title = animated.project.titles[1]!
  expect([91, 95, 99, 145, 149, 150].map((frame) => getVideoTitleOpacity(title, frame))).toEqual([0, 0.5, 1, 0.5, 0, 0])
  const reset = applyVideoEditOps(animated.project, [{ op: 'updateTitle', titleId: outro.id, animation: null }])
  expect(reset).toEqual({ ok: true, project: sample })
})

test('title style patches round-trip without overwriting other fields or rewriting defaults', () => {
  expect(getVideoTitleStyle(outro)).toEqual(VIDEO_TITLE_DEFAULT_STYLE)
  const noOp = applyVideoEditOps(sample, [{ op: 'updateTitle', titleId: outro.id, animation: null, style: VIDEO_TITLE_DEFAULT_STYLE }])
  if (!noOp.ok) throw new Error(noOp.error)
  expect(noOp.project).toBe(sample)

  const edited = applyVideoEditOps(sample, [
    { op: 'updateTitle', titleId: outro.id, style: { fontSize: 7.5, fontWeight: 800, color: '#FFE386' } },
    { op: 'updateTitle', titleId: outro.id, animation: 'slide-in', style: { align: 'left', placement: 'lower-third' } },
  ])
  if (!edited.ok) throw new Error(edited.error)
  const roundTrip = videoProjectSchema.parse(JSON.parse(JSON.stringify(edited.project)))
  expect(roundTrip.titles).toEqual([intro, {
    ...outro, animation: 'slide-in',
    style: { fontSize: 7.5, fontWeight: 800, color: '#FFE386', align: 'left', placement: 'lower-third' },
  }])
  expect(applyVideoEditOps(roundTrip, [{ op: 'updateTitle', titleId: outro.id, animation: null, style: null }]))
    .toEqual({ ok: true, project: sample })
})

test('title style rejects unsupported values in both project data and edit batches', () => {
  for (const style of [{ fontSize: 13 }, { fontWeight: 750 }, { color: 'transparent' }, { placement: 'top' }]) {
    expect(applyVideoEditOps(sample, [{ op: 'updateTitle', titleId: outro.id, style }]).ok).toBe(false)
    expect(videoProjectSchema.safeParse({ ...sample, titles: [{ ...outro, style }] }).success).toBe(false)
  }
})

test('slide-in keeps its shared frame boundaries even when a title is only one or two frames long', () => {
  const title = { ...outro, animation: 'slide-in' } as const
  expect([90, 91, 97, 103, 149, 150].map((frame) => getVideoTitleSlideOffset(title, frame)))
    .toEqual([0, 0.12, 0.015, 0, 0, 0])
  expect([90, 91, 97, 149, 150].map((frame) => getVideoTitleOpacity(title, frame))).toEqual([0, 1, 1, 1, 0])
  expect(getVideoTitleSlideOffset({ ...title, endFrame: 92 }, 91)).toBe(0)
  expect([91, 92].map((frame) => getVideoTitleSlideOffset({ ...title, endFrame: 93 }, frame))).toEqual([0.12, 0])
})

test('applies trim, reorder, mute, title and aspect edits in a batch without shifting titles', () => {
  const result = applyVideoEditOps(sample, [
    { op: 'addClip', clip: { ...clipB, id: 'c' }, beforeClipId: 'b' },
    { op: 'moveClip', clipId: 'b', beforeClipId: 'a' },
    { op: 'trimClip', clipId: 'a', sourceInFrame: 50, sourceOutFrame: 120 },
    { op: 'setClipMuted', clipId: 'a', muted: true },
    { op: 'removeClip', clipId: 'c' },
    { op: 'addTitle', title: { id: 'new', text: 'Short title', startFrame: 12, endFrame: 24 } },
    { op: 'updateTitle', titleId: 'new', text: 'Short title revised', endFrame: 30 },
    { op: 'removeTitle', titleId: 'intro' },
    { op: 'setAspect', aspect: 'portrait' },
  ])
  expect(result).toEqual({ ok: true, project: {
    ...sample,
    aspect: 'portrait',
    clips: [clipB, { ...clipA, sourceInFrame: 50, sourceOutFrame: 120, muted: true }],
    media: getVideoMedia({ ...sample, clips: [clipB, clipA] }),
    titles: [outro, { id: 'new', text: 'Short title revised', startFrame: 12, endFrame: 30 }],
  } })
  expect(sample.clips).toEqual([clipA, clipB])
})

test('an old project exposes one media entry per asset and keeps it when the timeline clip is removed', () => {
  const legacy = { ...sample, clips: [clipA, { ...clipA, id: 'another', name: 'Second selection' }, clipB] }
  expect(getVideoMedia(legacy)).toEqual([
    { kind: 'video', name: clipA.name, assetRef: clipA.assetRef, sourceDurationFrames: 140 },
    { kind: 'image', name: clipB.name, assetRef: clipB.assetRef },
  ])
  const result = applyVideoEditOps(legacy, [{ op: 'removeClip', clipId: 'b' }])
  expect(result.ok).toBe(true)
  if (!result.ok) throw new Error(result.error)
  expect(result.project.clips).toHaveLength(2)
  expect(result.project.media).toEqual(getVideoMedia(legacy))
  expect(getVideoMedia(result.project)).toEqual(getVideoMedia(legacy))
})

test('unused media can be imported with zero timeline duration and removed without losing clips', () => {
  const result = applyVideoEditOps(EMPTY_VIDEO_PROJECT, [{ op: 'addMedia', media: spare }, { op: 'addMedia', media: spare }])
  if (!result.ok) throw new Error(result.error)
  expect(result.project.media).toEqual([spare])
  expect(getVideoTimeline(result.project).durationFrames).toBe(0)
  const roundTrip = videoProjectSchema.parse(JSON.parse(JSON.stringify(result.project)))
  expect(getVideoMedia(roundTrip)).toEqual([spare])
  expect(applyVideoEditOps(sample, [{ op: 'removeMedia', assetRef: clipA.assetRef }]).ok).toBe(false)
  expect(applyVideoEditOps(roundTrip, [{ op: 'removeMedia', assetRef: spare.assetRef }])).toEqual({
    ok: true, project: { ...roundTrip, media: [] },
  })
})

test('explicit gallery removal clears captions only after the last placement of their source is removed', () => {
  const duplicate = { ...clipA, id: 'reused-opening' }
  const otherClip = { ...clipA, id: 'other-source', assetRef: clipB.assetRef }
  const otherCue = { ...cue, id: 'other-cue', assetRef: otherClip.assetRef }
  const project = {
    ...sample, clips: [clipA, duplicate, otherClip], captions: [cue, otherCue], audio: track,
  }
  const removeSource = { op: 'removeMedia', assetRef: clipA.assetRef }
  const onePlacementLeft = applyVideoEditOps(project, [{ op: 'removeClip', clipId: clipA.id }])
  if (!onePlacementLeft.ok) throw new Error(onePlacementLeft.error)
  expect(applyVideoEditOps(onePlacementLeft.project, [removeSource]).ok).toBe(false)
  expect(applyVideoEditOps(onePlacementLeft.project, [{ op: 'removeMedia', assetRef: track.assetRef }]).ok).toBe(false)

  const unused = applyVideoEditOps(onePlacementLeft.project, [{ op: 'removeClip', clipId: duplicate.id }])
  if (!unused.ok) throw new Error(unused.error)
  expect(unused.project.captions).toEqual([cue, otherCue])
  expect(getVideoMedia(unused.project)).toContainEqual({
    kind: 'video', name: clipA.name, assetRef: clipA.assetRef, sourceDurationFrames: clipA.sourceDurationFrames,
  })

  expect(applyVideoEditOps(unused.project, [removeSource])).toEqual({
    ok: true,
    project: {
      ...unused.project,
      media: getVideoMedia(unused.project).filter(({ assetRef }) => assetRef !== clipA.assetRef),
      captions: [otherCue],
    },
  })
})

test('gallery rows are bounded, unique, and require an artifact asset ref and video duration', () => {
  const full = Array.from({ length: VIDEO_MAX_MEDIA }, (_, i) => ({ ...spare, assetRef: `/_asset/${i.toString(16).padStart(8, '0')}-1234-1234-1234-123456789abc` }))
  expect(videoProjectSchema.safeParse({ ...EMPTY_VIDEO_PROJECT, media: full }).success).toBe(true)
  for (const media of [
    [spare, spare],
    [...full, spare],
    [{ ...spare, kind: 'video' }],
    [{ ...spare, assetRef: 'https://media.example.com/still.png' }],
  ]) expect(videoProjectSchema.safeParse({ ...EMPTY_VIDEO_PROJECT, media }).success).toBe(false)
  expect(videoProjectSchema.safeParse({ ...sample, media: full }).success).toBe(false)
})

test('refuses the whole edit batch on invalid operations and conflicting IDs', () => {
  for (const op of [
    { op: 'splitClip', clipId: 'a', atFrame: 90, newClipId: 'c' },
    { op: 'splitClip', clipId: 'a', atFrame: 41, newClipId: 'intro' },
    { op: 'moveClip', clipId: 'a', beforeClipId: 'missing' },
    { op: 'trimClip', clipId: 'a', sourceInFrame: 20, sourceOutFrame: 141 },
    { op: 'setClipMuted', clipId: 'b', muted: true },
    { op: 'setAspect', aspect: 'square', unexpected: true },
  ]) {
    expect(applyVideoEditOps(sample, [{ op: 'setAspect', aspect: 'square' }, op]).ok).toBe(false)
    expect(sample.aspect).toBe('landscape')
    expect(sample.clips).toEqual([clipA, clipB])
  }
})
