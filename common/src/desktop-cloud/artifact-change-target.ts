import { z } from 'zod/v4'
import { videoCommentAnchorSchema } from './artifact-kinds/video-targets'

/** Stable locations in a committed Buffy edit. The enclosing artifact event carries its saved revision. */
export const artifactChangeTargetSchema = z.discriminatedUnion('kind', [
  z.strictObject({ kind: z.literal('slides'), slideId: z.string().min(1).max(64) }),
  z.strictObject({
    kind: z.literal('video'),
    playheadFrame: z.number().int().nonnegative(),
    anchor: videoCommentAnchorSchema.optional(),
  }),
])

export type ArtifactChangeTarget = z.infer<typeof artifactChangeTargetSchema>
