import { Effect, Layer, Stream } from "effect"
import { AI } from "./ai.js"
import { generateWith } from "./route/client.js"

type Interface = AI.Interface

/** Any part of `AI`: text operations at the top, and any subset of each media group. */
export type Implementation = Partial<
  Pick<Interface, "stream" | "generate" | "compact"> & {
    readonly [Group in Exclude<keyof Interface, "stream" | "generate" | "compact">]: Partial<Interface[Group]>
  }
>

/**
 * A full `AI` service from the parts a test provides. `generate` collects `stream` when only `stream` is given, as
 * `AI` does. Calling anything else fails with a "not implemented in this test" defect, so unexpected calls show up
 * instead of reaching a provider.
 */
export const make = (implementation: Implementation): Interface => ({
  stream: implementation.stream ?? stream("stream"),
  generate:
    implementation.generate ??
    (implementation.stream === undefined ? effect("generate") : generateWith(implementation.stream)),
  compact: implementation.compact ?? effect("compact"),
  image: {
    generate: implementation.image?.generate ?? effect("image.generate"),
    stream: implementation.image?.stream ?? stream("image.stream"),
    start: implementation.image?.start ?? effect("image.start"),
    status: implementation.image?.status ?? effect("image.status"),
    result: implementation.image?.result ?? effect("image.result"),
    cancel: implementation.image?.cancel ?? effect("image.cancel"),
  },
  video: {
    generate: implementation.video?.generate ?? effect("video.generate"),
    stream: implementation.video?.stream ?? stream("video.stream"),
    start: implementation.video?.start ?? effect("video.start"),
    status: implementation.video?.status ?? effect("video.status"),
    result: implementation.video?.result ?? effect("video.result"),
    cancel: implementation.video?.cancel ?? effect("video.cancel"),
  },
  speech: {
    generate: implementation.speech?.generate ?? effect("speech.generate"),
    stream: implementation.speech?.stream ?? stream("speech.stream"),
    start: implementation.speech?.start ?? effect("speech.start"),
    status: implementation.speech?.status ?? effect("speech.status"),
    result: implementation.speech?.result ?? effect("speech.result"),
    cancel: implementation.speech?.cancel ?? effect("speech.cancel"),
  },
  transcription: {
    generate: implementation.transcription?.generate ?? effect("transcription.generate"),
    stream: implementation.transcription?.stream ?? stream("transcription.stream"),
    start: implementation.transcription?.start ?? effect("transcription.start"),
    status: implementation.transcription?.status ?? effect("transcription.status"),
    result: implementation.transcription?.result ?? effect("transcription.result"),
    cancel: implementation.transcription?.cancel ?? effect("transcription.cancel"),
  },
  decision: {
    generate: implementation.decision?.generate ?? effect("decision.generate"),
  },
  embedding: {
    generate: implementation.embedding?.generate ?? effect("embedding.generate"),
  },
})

/** `AI` provided by `make(implementation)`. */
export const layer = (implementation: Implementation) => Layer.succeed(AI.Service, make(implementation))

const notImplemented = (operation: string) => new Error(`AI.${operation} is not implemented in this test`)

const effect = (operation: string) => () => Effect.die(notImplemented(operation))

const stream = (operation: string) => () => Stream.die(notImplemented(operation))

export * as TestAI from "./test-ai.js"
